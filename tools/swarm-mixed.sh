#!/bin/sh
# Level 2 load test: real Claude Code agents (Haiku) working among simulated ones, all against
# one State daemon in a throwaway repository. Measures what State tells the real agents, what
# they do with it, and what the run costs.
#
#   ANTHROPIC_API_KEY=... tools/swarm-mixed.sh [REAL=10] [SIM=90] [MINUTES=15]
#   doppler run -p <project> -c <config> -- tools/swarm-mixed.sh 10 90 15
#
# Nothing outside the scratch folder is touched: the real agents run with their own
# CLAUDE_CONFIG_DIR (your settings, hooks and MCP servers are not loaded), only the tools listed
# below, and a spending cap each.
set -eu
REAL=${1:-10}
SIM=${2:-90}
MINUTES=${3:-15}
MODEL=${STATE_MIXED_MODEL:-claude-haiku-5-5}
BUDGET=${STATE_MIXED_BUDGET:-1}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="$ROOT/target/release"
W=${STATE_MIXED_DIR:-${TMPDIR:-/tmp}/state-mixed-$$}
[ -n "${ANTHROPIC_API_KEY:-}" ] || { echo "ANTHROPIC_API_KEY is not set" >&2; exit 1; }
[ -x "$BIN/state" ] && [ -x "$BIN/state-hook" ] || { echo "build first: cargo build --release" >&2; exit 1; }
command -v claude >/dev/null || { echo "claude (Claude Code) is not installed" >&2; exit 1; }

rm -rf "$W"; mkdir -p "$W/home" "$W/claude" "$W/logs" "$W/real"
"$BIN/state" bench swarm --setup "$W/repo" --files 400 >/dev/null
PORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
URL="http://127.0.0.1:$PORT"
STATE_DIR="$W/data" STATE_ADDR="127.0.0.1:$PORT" HOME="$W/home" "$BIN/state" serve > "$W/logs/daemon.log" 2>&1 &
DAEMON=$!
trap 'kill $DAEMON 2>/dev/null || true' EXIT
for _ in $(seq 50); do curl -fs "$URL/v1/health" >/dev/null 2>&1 && break; sleep 0.1; done

python3 - "$W" "$BIN" "$URL" <<'EOF'
import json, sys
W, BIN, URL = sys.argv[1:]
hook = f"'{BIN}/state-hook' claude"
events = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "SessionEnd"]
hooks = {e: [dict({"hooks": [{"type": "command", "command": hook, "timeout": 3}]}, **({"matcher": "Write|Edit|MultiEdit|NotebookEdit|Bash"} if e == "PreToolUse" else {}))] for e in events}
json.dump({"hooks": hooks}, open(f"{W}/claude/settings.json", "w"), indent=1)
json.dump({"mcpServers": {"state": {"command": f"{BIN}/state", "args": ["mcp", "claude"], "env": {"STATE_URL": URL}}}}, open(f"{W}/mcp.json", "w"))
EOF

# Tasks that overlap on purpose: shared API changes and their users, two agents on one file, a
# lock and someone who needs the locked file, a decision, a read-only survey.
task() {
  case $(( $1 % 10 )) in
    0) echo "Add a required field currency: string to the Order interface in src/shared/h0.ts, and update any code in src/ that builds an Order." ;;
    1) echo "Write an exported function orderTotal(orders: Order[]): number in src/m3.ts that sums total, importing Order from ./shared/h0." ;;
    2) echo "Change getUser in src/shared/h1.ts to take an options object { id: string; fresh?: boolean } instead of an id string, and update its callers in src/." ;;
    3) echo "Add a route GET /api/orders/:id to the router in src/shared/h2.ts that returns an empty object." ;;
    4) echo "Rename the function f10 in src/m10.ts to computeTen and update every import of it in src/." ;;
    5) echo "Add input validation to f10 in src/m10.ts: throw an Error when x is negative." ;;
    6) echo "Lock src/m20.ts with state_claim first. Then refactor f20 in src/m20.ts so the number it adds is a named const. Release the lock with state_release when done." ;;
    7) echo "Add a one-line JSDoc comment above each exported function in src/m20.ts and src/m21.ts." ;;
    8) echo "Record a decision with state_decide that money amounts are integers in cents. Then add a comment to the Order interface in src/shared/h0.ts saying total is in cents." ;;
    9) echo "List every file in src/ that calls fetch('/api/orders' in a new file ORDERS_CALLERS.md at the repository root." ;;
  esac
}

echo "mixed run: $REAL real agents ($MODEL) + $SIM simulated, $MINUTES min, daemon $URL, in $W"
"$BIN/state" bench swarm --agents "$SIM" --minutes "$MINUTES" --pace 5 --repo "$W/repo" --url "$URL" --out "$W/sim.json" > "$W/logs/sim.txt" 2>&1 &
SIMPID=$!
sleep 20  # let the simulated agents get going first

i=0
PIDS=""
while [ $i -lt "$REAL" ]; do
  wt="$W/real/r$i"
  git -C "$W/repo" worktree add -q "$wt" -b "real$i"
  prompt="$(task $i) You work in a shared repository alongside many other agents, coordinated through State: follow what it tells you. When you are done, commit your change on your branch with git."
  ( cd "$wt" && CLAUDE_CONFIG_DIR="$W/claude" STATE_URL="$URL" HOME="$W/home" claude -p "$prompt" \
      --model "$MODEL" --strict-mcp-config --mcp-config "$W/mcp.json" \
      --allowedTools "Read,Edit,Write,MultiEdit,Grep,Glob,TodoWrite,mcp__state,Bash(git add:*),Bash(git commit:*),Bash(git status:*),Bash(git diff:*),Bash(git log:*),Bash(ls:*)" \
      --max-budget-usd "$BUDGET" --output-format stream-json --verbose < /dev/null > "$W/logs/real$i.jsonl" 2> "$W/logs/real$i.err" ) &
  PIDS="$PIDS $!"
  i=$((i + 1))
  sleep 3
done
# wait for the agents only: a bare `wait` would also wait for the daemon, which never exits
for p in $SIMPID $PIDS; do wait "$p" || true; done
kill $DAEMON 2>/dev/null || true
sleep 1
python3 "$ROOT/tools/swarm_mixed_report.py" "$W" "$REAL"
