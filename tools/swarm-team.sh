#!/bin/sh
# Level 3 load test: a team of real Claude Code agents (Haiku) building features in one service
# at once. Each agent has its own clone of the repository; they share a remote (`origin`, branch
# main) and a backlog of 113 tasks in State, many of which touch the same shared files. Each agent
# takes a task, does it, runs the tests, rebases, pushes, marks it done, and takes the next.
# Measures what got done, whether main still passes its tests, what State told the agents and
# what it cost.
#
#   doppler run -p <project> -c <config> -- tools/swarm-team.sh [AGENTS=50] [BUDGET_EACH=0.10] [MINUTES=40]
#
# The spend is capped: AGENTS x BUDGET_EACH dollars at most. Nothing outside the scratch folder
# is touched: the agents run with their own CLAUDE_CONFIG_DIR and HOME, only the tools listed
# below, and push only to the scratch remote.
set -eu
AGENTS=${1:-50}
BUDGET=${2:-0.10}
MINUTES=${3:-40}
MODEL=${STATE_TEAM_MODEL:-claude-haiku-5-5}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="$ROOT/target/release"
W=${STATE_TEAM_DIR:-${TMPDIR:-/tmp}/state-team-$$}
[ -n "${ANTHROPIC_API_KEY:-}" ] || { echo "ANTHROPIC_API_KEY is not set" >&2; exit 1; }
[ -x "$BIN/state" ] && [ -x "$BIN/state-hook" ] || { echo "build first: cargo build --release" >&2; exit 1; }
command -v claude >/dev/null && command -v node >/dev/null || { echo "needs claude (Claude Code) and node" >&2; exit 1; }

rm -rf "$W"; mkdir -p "$W/home" "$W/claude" "$W/logs" "$W/real"
python3 "$ROOT/tools/team_app.py" "$W/seed"
git -C "$W/seed" init -q -b main && git -C "$W/seed" add -A && git -C "$W/seed" -c user.name=seed -c user.email=seed@example.invalid commit -qm "shop: twenty resources, router, client, tests"
git clone -q --bare "$W/seed" "$W/origin.git"

PORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
URL="http://127.0.0.1:$PORT"
STATE_DIR="$W/data" STATE_ADDR="127.0.0.1:$PORT" HOME="$W/home" "$BIN/state" serve > "$W/logs/daemon.log" 2>&1 &
DAEMON=$!
trap 'kill $DAEMON 2>/dev/null || true' EXIT
for _ in $(seq 50); do curl -fs "$URL/v1/health" >/dev/null 2>&1 && break; sleep 0.1; done

python3 - "$W" "$BIN" "$URL" "$ROOT" <<'EOF'
import json, sys, urllib.request
W, BIN, URL, ROOT = sys.argv[1:]
hook = f"'{BIN}/state-hook' claude"
events = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "SessionEnd"]
hooks = {e: [dict({"hooks": [{"type": "command", "command": hook, "timeout": 3}]}, **({"matcher": "Write|Edit|MultiEdit|NotebookEdit|Bash"} if e == "PreToolUse" else {}))] for e in events}
json.dump({"hooks": hooks}, open(f"{W}/claude/settings.json", "w"), indent=1)
json.dump({"mcpServers": {"state": {"command": f"{BIN}/state", "args": ["mcp", "claude"], "env": {"STATE_URL": URL}}}}, open(f"{W}/mcp.json", "w"))
# the backlog, created by the human; dependencies by key
sys.path.insert(0, f"{ROOT}/tools")
import team_app
ids = {}
def rpc(method, params):
    req = urllib.request.Request(f"{URL}/v1/rpc", data=json.dumps({"method": method, "params": params}).encode(), headers={"content-type": "application/json", "x-state": "1"})
    return json.load(urllib.request.urlopen(req))
for t in team_app.backlog():
    r = rpc("task.create", {"kind": "human", "title": t["title"], "detail": t["detail"] + " Files: " + ", ".join(t["resources"]), "deps": [ids[d] for d in t["deps"]]})
    ids[t["key"]] = r.get("id") or r.get("result", {}).get("id")
json.dump(ids, open(f"{W}/tasks.json", "w"), indent=1)
print(f"backlog: {len(ids)} tasks")
EOF

PROMPT="You are one of $AGENTS coding agents working on the same project at the same time, each in its own clone of the repository. You all push to the same remote, origin, branch main. State (the state_* tools) is how you coordinate with the others: follow what it tells you.

Work loop:
1. See the backlog with state_task (action list) and claim one open task (action claim). Claiming is atomic: if it fails, someone else has it, pick another. A task whose dependencies are not done cannot be claimed yet.
2. git pull --rebase origin main.
3. Do the task. Run npm test: every test must pass.
4. Commit, then git pull --rebase origin main (resolve any conflict, run npm test again) and git push origin HEAD:main. If the push is rejected, pull --rebase and push again.
5. Mark the task done with state_task (action update, status done).
Then take the next task. If the tasks left all wait on tasks others are still doing, wait for one with state_task (action list, wait_s 300) instead of stopping. Stop when no task is left, and say what you did."

echo "team run: $AGENTS agents ($MODEL), \$$BUDGET each (at most \$$(python3 -c "print(round($AGENTS*$BUDGET,2))")), $MINUTES min, daemon $URL, in $W"
i=0
PIDS=""
while [ $i -lt "$AGENTS" ]; do
  wt="$W/real/r$i"
  git clone -q "$W/origin.git" "$wt"
  git -C "$wt" config user.name "agent r$i" && git -C "$wt" config user.email "r$i@example.invalid"
  ( cd "$wt" && CLAUDE_CONFIG_DIR="$W/claude" STATE_URL="$URL" HOME="$W/home" timeout "$((MINUTES * 60))" claude -p "$PROMPT" \
      --model "$MODEL" --strict-mcp-config --mcp-config "$W/mcp.json" \
      --allowedTools "Read,Edit,Write,MultiEdit,Grep,Glob,TodoWrite,mcp__state,Bash(git:*),Bash(npm test:*),Bash(npm run test:*),Bash(node --test:*),Bash(ls:*),Bash(cat:*),Bash(grep:*),Bash(head:*),Bash(tail:*),Bash(wc:*)" \
      --max-budget-usd "$BUDGET" --output-format stream-json --verbose < /dev/null > "$W/logs/real$i.jsonl" 2> "$W/logs/real$i.err" ) &
  PIDS="$PIDS $!"
  i=$((i + 1))
  sleep 2
done
for p in $PIDS; do wait "$p" || true; done
kill $DAEMON 2>/dev/null || true
sleep 1
python3 "$ROOT/tools/swarm_mixed_report.py" "$W" "$AGENTS"
python3 "$ROOT/tools/swarm_team_report.py" "$W" "$AGENTS"
