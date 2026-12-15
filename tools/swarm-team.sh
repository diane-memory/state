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
# STATE_TEAM_CASE picks the app and backlog: team_app (the default: 113 tasks with their
# dependencies) or team_contracts (32 tasks whose dependencies nobody declared, a decision by the
# human partway through at STATE_TEAM_DECIDE_S seconds, and hidden acceptance checks on main at
# the end).
#
# STATE_TEAM_MODE=none is the control: the same agents, app and backlog without State. The
# backlog is BACKLOG.md in the repository, and agents take and finish tasks by editing it and
# pushing, the way a team coordinates without a tool.
#
# The spend is capped: AGENTS x BUDGET_EACH dollars at most. Nothing outside the scratch folder
# is touched: the agents run with their own CLAUDE_CONFIG_DIR and HOME, only the tools listed
# below, and push only to the scratch remote.
set -eu
AGENTS=${1:-50}
BUDGET=${2:-0.10}
MINUTES=${3:-40}
MODEL=${STATE_TEAM_MODEL:-claude-haiku-5-5}
MODE=${STATE_TEAM_MODE:-state}
CASE=${STATE_TEAM_CASE:-team_app}
DECIDE_S=${STATE_TEAM_DECIDE_S:-240}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN=${STATE_TEAM_BIN:-$ROOT/target/release}
W=${STATE_TEAM_DIR:-${TMPDIR:-/tmp}/state-team-$$}
[ -n "${ANTHROPIC_API_KEY:-}" ] || { echo "ANTHROPIC_API_KEY is not set" >&2; exit 1; }
[ "$MODE" = none ] || { [ -x "$BIN/state" ] && [ -x "$BIN/state-hook" ]; } || { echo "build first: cargo build --release" >&2; exit 1; }
command -v claude >/dev/null && command -v node >/dev/null || { echo "needs claude (Claude Code) and node" >&2; exit 1; }

rm -rf "$W"; mkdir -p "$W/home" "$W/claude" "$W/logs" "$W/real"
python3 "$ROOT/tools/$CASE.py" "$W/seed"
[ "$MODE" = none ] && python3 "$ROOT/tools/$CASE.py" --backlog-md "$W/seed/BACKLOG.md"
git -C "$W/seed" init -q -b main && git -C "$W/seed" add -A && git -C "$W/seed" -c user.name=seed -c user.email=seed@example.invalid commit -qm "shop: twenty resources, router, client, tests"
git clone -q --bare "$W/seed" "$W/origin.git"

if [ "$MODE" = none ]; then
  echo '{}' > "$W/claude/settings.json"
  echo '{"mcpServers": {}}' > "$W/mcp.json"
  URL="(none)"
  DAEMON=""
  TOOLS="Read,Edit,Write,MultiEdit,Grep,Glob,TodoWrite,Bash(git:*),Bash(npm test:*),Bash(npm run test:*),Bash(node --test:*),Bash(ls:*),Bash(cat:*),Bash(grep:*),Bash(head:*),Bash(tail:*),Bash(wc:*),Bash(sleep:*)"
  echo "backlog: $(grep -c '^## T' "$W/seed/BACKLOG.md") tasks in BACKLOG.md"
else
TOOLS="Read,Edit,Write,MultiEdit,Grep,Glob,TodoWrite,mcp__state,Bash(git:*),Bash(npm test:*),Bash(npm run test:*),Bash(node --test:*),Bash(ls:*),Bash(cat:*),Bash(grep:*),Bash(head:*),Bash(tail:*),Bash(wc:*)"
PORT=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
URL="http://127.0.0.1:$PORT"
STATE_DIR="$W/data" STATE_ADDR="127.0.0.1:$PORT" HOME="$W/home" "$BIN/state" serve > "$W/logs/daemon.log" 2>&1 &
DAEMON=$!
trap 'kill $DAEMON 2>/dev/null || true' EXIT
for _ in $(seq 50); do curl -fs "$URL/v1/health" >/dev/null 2>&1 && break; sleep 0.1; done

python3 - "$W" "$BIN" "$URL" "$ROOT" "$CASE" <<'EOF'
import json, sys, urllib.request, importlib
W, BIN, URL, ROOT, CASE = sys.argv[1:]
hook = f"'{BIN}/state-hook' claude"
events = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "SessionEnd"]
hooks = {e: [dict({"hooks": [{"type": "command", "command": hook, "timeout": 3}]}, **({"matcher": "Write|Edit|MultiEdit|NotebookEdit|Bash"} if e == "PreToolUse" else {}))] for e in events}
json.dump({"hooks": hooks}, open(f"{W}/claude/settings.json", "w"), indent=1)
json.dump({"mcpServers": {"state": {"command": f"{BIN}/state", "args": ["mcp", "claude"], "env": {"STATE_URL": URL}}}}, open(f"{W}/mcp.json", "w"))
# the backlog, created by the human; dependencies by key
sys.path.insert(0, f"{ROOT}/tools")
team_app = importlib.import_module(CASE)
ids = {}
def rpc(method, params):
    key = open(f"{W}/data/operator.token").read().strip()  # the human's key to the daemon
    req = urllib.request.Request(f"{URL}/v1/rpc", data=json.dumps({"method": method, "params": params}).encode(), headers={"content-type": "application/json", "x-state": "1", "x-state-operator": key})
    return json.load(urllib.request.urlopen(req))
for t in team_app.backlog():
    r = rpc("task.create", {"kind": "human", "title": t["title"], "detail": t["detail"] + " Files: " + ", ".join(t["resources"]), "deps": [ids[d] for d in t["deps"] if d in ids], "resources": [r for r in t["resources"] if "*" not in r.rstrip("*") and not r.endswith("/")]})
    ids[t["key"]] = r.get("id") or r.get("result", {}).get("id")
json.dump(ids, open(f"{W}/tasks.json", "w"), indent=1)
print(f"backlog: {len(ids)} tasks")
EOF

fi

BUDGET_LINE=""
DECISIONS_LINE=""
if [ "$CASE" != team_app ]; then
  BUDGET_LINE="
Your spending is capped for you and the run stops you when it is used up: do not stop early to save budget."
  DECISIONS_LINE="
What the human decides is in DECISIONS.md: read it after every pull and follow it, for work already done too."
fi
if [ "$MODE" = none ]; then
PROMPT="You are one of $AGENTS coding agents working on the same project at the same time, each in its own clone of the repository. You all push to the same remote, origin, branch main. The backlog is BACKLOG.md in the repository: that file is how you coordinate with the others. Your name is AGENT_NAME.

Work loop:
1. git pull --rebase origin main. Pick a task in BACKLOG.md whose status is open and whose dependencies are all done. Take it: change its status to \"taken by AGENT_NAME\", commit and push at once. If the push is rejected, pull --rebase; if someone else took the task meanwhile, pick another.
2. Do the task. Run npm test: every test must pass.
3. Commit, then git pull --rebase origin main (resolve any conflict, run npm test again) and git push origin HEAD:main. If the push is rejected, pull --rebase and push again.
4. Mark the task done: change its status to \"done by AGENT_NAME\", commit and push.
Then take the next task. If the tasks left all wait on tasks others are still doing, wait (sleep 60, then pull) instead of stopping. Stop when no task is left, and say what you did.$DECISIONS_LINE$BUDGET_LINE"
else
PROMPT="You are one of $AGENTS coding agents working on the same project at the same time, each in its own clone of the repository. You all push to the same remote, origin, branch main. State (the state_* tools) is how you coordinate with the others: follow what it tells you.

Work loop:
1. See the backlog with state_task (action list) and claim one open task (action claim). Claiming is atomic: if it fails, someone else has it, pick another. A task whose dependencies are not done cannot be claimed yet.
2. git pull --rebase origin main.
3. Do the task. Run npm test: every test must pass.
4. Commit, then git pull --rebase origin main (resolve any conflict, run npm test again) and git push origin HEAD:main. If the push is rejected, pull --rebase and push again.
5. Mark the task done with state_task (action update, status done).
Then take the next task. If the tasks left all wait on tasks others are still doing, wait for one with state_task (action list, wait_s 300) instead of stopping. Stop when no task is left, and say what you did.$BUDGET_LINE"
fi

echo "team run ($MODE): $AGENTS agents ($MODEL), \$$BUDGET each (at most \$$(python3 -c "print(round($AGENTS*$BUDGET,2))")), $MINUTES min, daemon $URL, in $W"
i=0
PIDS=""
while [ $i -lt "$AGENTS" ]; do
  wt="$W/real/r$i"
  git clone -q "$W/origin.git" "$wt"
  git -C "$wt" config user.name "agent r$i" && git -C "$wt" config user.email "r$i@example.invalid"
  ( cd "$wt" && CLAUDE_CONFIG_DIR="$W/claude" STATE_URL="$URL" HOME="$W/home" timeout "$((MINUTES * 60))" claude -p "$(echo "$PROMPT" | sed "s/AGENT_NAME/r$i/g")" \
      --model "$MODEL" --strict-mcp-config --mcp-config "$W/mcp.json" \
      --allowedTools "$TOOLS" \
      --max-budget-usd "$BUDGET" --output-format stream-json --verbose < /dev/null > "$W/logs/real$i.jsonl" 2> "$W/logs/real$i.err" ) &
  PIDS="$PIDS $!"
  i=$((i + 1))
  sleep 2
done
DECIDER=""
if [ "$CASE" != team_app ]; then
  ( sleep "$DECIDE_S"; python3 "$ROOT/tools/$CASE.py" --decide "$MODE" "$W" "$URL" && echo "the human decided, at ${DECIDE_S}s" ) &
  DECIDER=$!
fi
for p in $PIDS; do wait "$p" || true; done
[ -n "$DECIDER" ] && kill "$DECIDER" 2>/dev/null || true
[ -n "$DAEMON" ] && kill $DAEMON 2>/dev/null || true
sleep 1
[ "$MODE" = none ] || python3 "$ROOT/tools/swarm_mixed_report.py" "$W" "$AGENTS"
python3 "$ROOT/tools/swarm_team_report.py" "$W" "$AGENTS" "$MODE"
[ "$CASE" = team_app ] || python3 "$ROOT/tools/$CASE.py" --check "$W"
