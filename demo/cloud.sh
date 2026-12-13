#!/usr/bin/env bash
# The same scenario as demo/scenario.sh, but across machines: one cloud workspace and two edges.
# Claude's worktree is on edge "laptop", Codex's on edge "devbox"; neither edge sees the other's
# files. Everything they learn about each other goes through the cloud.
#
#   demo/cloud.sh                         # cloud on SQLite
#   DATABASE_URL=postgres://… demo/cloud.sh   # cloud on Postgres
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
BIN="${BIN:-$HERE/../target/release/state}"
WORK="${WORK:-/tmp/state-cloud-demo}"
CPORT="${CPORT:-18080}"; APORT="${APORT:-17771}"; BPORT="${BPORT:-17772}"
rm -rf "$WORK"; mkdir -p "$WORK"
pids=()
cleanup() { for p in "${pids[@]}"; do kill "$p" 2>/dev/null || true; done; wait 2>/dev/null || true; }
trap cleanup EXIT

export STATE_PUBLIC_URL="http://127.0.0.1:$CPORT"
STATE_DIR="$WORK/cloud" PORT="$CPORT" "$BIN" cloud init demo > "$WORK/init.txt"
WS=$(awk '/^workspace/{print $2}' "$WORK/init.txt"); ADMIN=$(awk '/^admin/{print $2}' "$WORK/init.txt")
TA=$(STATE_DIR="$WORK/cloud" "$BIN" cloud token "$WS" laptop operator)
TB=$(STATE_DIR="$WORK/cloud" "$BIN" cloud token "$WS" devbox agent)
STATE_DIR="$WORK/cloud" PORT="$CPORT" "$BIN" serve --cloud 2> "$WORK/cloud.log" & pids+=($!)
for _ in $(seq 50); do curl -sf "http://127.0.0.1:$CPORT/healthz" >/dev/null && break; sleep 0.1; done
UP="http://127.0.0.1:$CPORT/w/$WS"
STATE_DIR="$WORK/a" STATE_ADDR="127.0.0.1:$APORT" "$BIN" serve --upstream "$UP" --token "$TA" 2> "$WORK/edge-a.log" & pids+=($!)
STATE_DIR="$WORK/b" STATE_ADDR="127.0.0.1:$BPORT" "$BIN" serve --upstream "$UP" --token "$TB" 2> "$WORK/edge-b.log" & pids+=($!)
for p in $APORT $BPORT; do for _ in $(seq 50); do curl -sf "http://127.0.0.1:$p/v1/health" >/dev/null && break; sleep 0.1; done; done
printf '\033[1mcloud\033[0m %s   \033[1medges\033[0m laptop :%s, devbox :%s\n' "$UP" "$APORT" "$BPORT"

CLONES=1 DASHBOARD="$UP/#token=$ADMIN" URL_CLAUDE="http://127.0.0.1:$APORT" URL_CODEX="http://127.0.0.1:$BPORT" PAUSE="${PAUSE:-0.8}" BIN="$BIN" ROOT="$WORK/repo" "$HERE/scenario.sh"

printf '\n\033[1mThe cloud'"'"'s view\033[0m\n'
curl -s -H "Authorization: Bearer $ADMIN" -H 'content-type: application/json' -d '{"method":"state.snapshot","params":{}}' "$UP/v1/rpc" | python3 -c '
import sys,json; d=json.load(sys.stdin); d=d.get("result",d)
print("  agents:   ", ", ".join(f"{a["name"]} ({a["status"]})" for a in d["agents"]))
print("  conflicts:", "; ".join(f"[{c["status"]}] {c["title"]}" for c in d["conflicts"]) or "none")
print("  version:  ", d["version"])'
if [ -n "${KEEP:-}" ]; then echo "  (running; ctrl-c to stop)"; wait; fi
