#!/bin/sh
# Live check of the operator feed (src/feed.rs): a person's own assistant hears what happened
# among the agents and passes it on. Twenty simulated agents work in a throwaway repository; a
# real Claude Code session (hooks + `state mcp operator`) and a real Codex session (MCP only, no
# hooks) act as the person's assistant.
#
#   ANTHROPIC_API_KEY=... tools/operator-live.sh
#   doppler run -p <project> -c <config> -- tools/operator-live.sh
#
# Nothing outside the scratch folder is touched: Claude Code runs with its own CLAUDE_CONFIG_DIR,
# Codex with --ignore-user-config; both talk only to the daemon started here.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN=${STATE_BIN:-$ROOT/target/debug}
W=${STATE_LIVE_DIR:-${TMPDIR:-/tmp}/state-operator-$$}
CLAUDE_MODEL=${STATE_LIVE_CLAUDE:-haiku}
CODEX_MODEL=${STATE_LIVE_CODEX:-gpt-6-luna}
[ -n "${ANTHROPIC_API_KEY:-}" ] || { echo "ANTHROPIC_API_KEY is not set" >&2; exit 1; }
[ -x "$BIN/state" ] && [ -x "$BIN/state-hook" ] || { echo "build first: cargo build" >&2; exit 1; }

rm -rf "$W"; mkdir -p "$W/home" "$W/claude" "$W/logs"
"$BIN/state" bench swarm --setup "$W/repo" --files 200 >/dev/null
PORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
URL="http://127.0.0.1:$PORT"
# news that needs nobody comes once a minute here (ten by default)
STATE_DIR="$W/data" STATE_ADDR="127.0.0.1:$PORT" HOME="$W/home" STATE_FEED_MIN=${STATE_FEED_MIN:-1} "$BIN/state" serve > "$W/logs/daemon.log" 2>&1 &
DAEMON=$!
trap 'kill $DAEMON 2>/dev/null || true' EXIT
for _ in $(seq 50); do curl -fs "$URL/v1/health" >/dev/null 2>&1 && break; sleep 0.1; done

python3 - "$W" "$BIN" "$URL" <<'EOF'
import json, sys
W, BIN, URL = sys.argv[1:]
hook = f"'{BIN}/state-hook' claude"
hooks = {e: [{"hooks": [{"type": "command", "command": hook, "timeout": 3}]}] for e in ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "SessionEnd"]}
json.dump({"hooks": hooks}, open(f"{W}/claude/settings.json", "w"), indent=1)
json.dump({"mcpServers": {"state": {"command": f"{BIN}/state", "args": ["mcp", "operator"], "env": {"STATE_URL": URL, "STATE_DIR": f"{W}/data"}}}}, open(f"{W}/mcp.json", "w"))
EOF

echo "operator live run: daemon $URL, in $W"
"$BIN/state" bench swarm --agents 20 --minutes 5 --pace 5 --repo "$W/repo" --url "$URL" --out "$W/sim.json" > "$W/logs/sim.txt" 2>&1 &
SIMPID=$!
sleep 10

op() {  # op NAME PROMPT [--resume ID]
  name=$1; shift; prompt=$1; shift
  ( cd "$W/repo" && CLAUDE_CONFIG_DIR="$W/claude" STATE_URL="$URL" HOME="$W/home" claude -p "$prompt" "$@" \
      --model "$CLAUDE_MODEL" --strict-mcp-config --mcp-config "$W/mcp.json" \
      --allowedTools "mcp__state,Read,Grep,Glob,Bash(ls:*),Bash(wc:*),Bash(find:*)" \
      --max-budget-usd 0.5 --output-format json < /dev/null > "$W/logs/$name.json" 2> "$W/logs/$name.err" ) || true
  python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("result",""))' "$W/logs/$name.json" > "$W/logs/$name.txt" 2>/dev/null || true
  echo "--- claude $name:"; cat "$W/logs/$name.txt"; echo
}

# 1. the person starts: their assistant looks at the agents once (and so becomes the operator)
op turn1 "I have started a lot of coding agents in this repository. Check through State whether anything needs me right now. Two sentences at most."
SESSION=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["session_id"])' "$W/logs/turn1.json")
sleep 75
# one of the agents has a question only the person can answer
curl -s "$URL/v1/rpc" -H 'content-type: application/json' -H 'x-state: 1' -d "{\"method\": \"note.send\", \"params\": {\"kind\": \"claude\", \"cwd\": \"$W/repo-swarm-wt/wt3\", \"to\": \"human\", \"text\": \"Should order totals be stored in cents or as decimals? I am blocked on src/shared/h0.ts until you decide.\"}}" > "$W/logs/note.json"
grep -q '"ok":true' "$W/logs/note.json" || echo "note.send failed: $(cat "$W/logs/note.json")"
sleep 5
# 2. the person asks about something else: the news comes with the answer, as an aside
op turn2 "Unrelated question: how many .ts files are in src/shared? Just the number." --resume "$SESSION"
sleep 75
# 3. in the middle of a task of its own: what needs nobody comes once its minute has passed
op turn3 "Read src/m3.ts and src/m4.ts and tell me in one sentence what they have in common." --resume "$SESSION"

# 4. Codex with State over MCP only (no hooks), in a folder of its own: it hears on its State calls
# Codex runs on the person's own subscription: STATE_LIVE_CODEX=none skips it
if [ "$CODEX_MODEL" != none ] && command -v codex >/dev/null; then
  ( cd "$W/repo/src" && STATE_URL="$URL" codex exec --ignore-user-config --skip-git-repo-check -m "$CODEX_MODEL" --sandbox read-only -c 'approval_policy="never"' \
      -c "mcp_servers.state.command=\"$BIN/state\"" -c 'mcp_servers.state.args=["mcp","operator"]' -c 'mcp_servers.state.default_tools_approval_mode="approve"' \
      -c "mcp_servers.state.env={STATE_URL=\"$URL\",STATE_DIR=\"$W/data\"}" \
      "I run many coding agents in this repository, coordinated through the State MCP server. Call state_attention once, then call state_watch (since = the version it reports, timeout_s 50) up to three times. Then tell me in at most four lines what happened among the agents that I should know." \
      < /dev/null > "$W/logs/codex.txt" 2> "$W/logs/codex.err" ) || true
  echo "--- codex:"; cat "$W/logs/codex.txt"; echo
fi

wait $SIMPID || true
echo "--- what the operators were handed (hook contexts and MCP replies are in the transcripts):"
grep -ho 'For your human[^"]*' "$W"/claude/projects/*/*.jsonl 2>/dev/null | head -c 3000; echo
grep -c 'For your human' "$W/logs/codex.err" "$W/logs/codex.txt" 2>/dev/null || true
echo "logs: $W/logs"
