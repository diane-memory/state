#!/usr/bin/env bash
# Live MVP run: real Claude Code (Haiku) and real Codex (gpt-6-luna) work at the same time in two
# worktrees of one repository. They never talk to each other; everything goes through `state`.
#
#   Claude Code: hooks (.claude/settings.json) + MCP (.mcp.json)
#   Codex:       MCP (+ the git scanner sees its edits). Codex hooks need a one-time human review
#                in the Codex TUI (/hooks) before they run, so this script does not rely on them.
#
#   demo/live.sh       # expects a daemon on $STATE_URL; spends a few cents of model tokens
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
BIN="$(cd "$HERE/.." && pwd)/target/release/state"
ROOT="${ROOT:-/tmp/state-live}"
CODEX_MODEL="${CODEX_MODEL:-gpt-6-luna}"
CLAUDE_MODEL="${CLAUDE_MODEL:-haiku}"
export STATE_URL="${STATE_URL:-http://127.0.0.1:7777}"

rm -rf "$ROOT"; mkdir -p "$ROOT/shop"; cd "$ROOT/shop"
git init -q -b main
git config user.email demo@example.com; git config user.name demo
mkdir -p server web/src
cat > server/sessions.ts <<'EOF'
export interface Session {
  token: string;
  userId: string;
  expiresAt: number;
}
export function issue(userId: string): Session {
  return { token: crypto.randomUUID(), userId, expiresAt: Date.now() + 3600_000 };
}
EOF
cat > server/auth.ts <<'EOF'
import { issue, Session } from './sessions';
import { router } from './router';
import { findUser } from './users';

export interface LoginRequest {
  email: string;
  password: string;
}

export async function login(req: LoginRequest): Promise<Session> {
  const user = await findUser(req.email, req.password);
  return issue(user.id);
}

router.post('/api/auth/login', async (req, res) => {
  res.json(await login(req.body));
});
EOF
echo "export const router = { post(path: string, h: unknown) {} };" > server/router.ts
echo "export async function findUser(...args: string[]) { return { id: args.join(':') }; }" > server/users.ts
echo "export const App = () => null;" > web/src/main.tsx
cat > AGENTS.md <<'EOF'
# Working in this repository

Other AI agents work on this repository at the same time, in other git worktrees. You cannot talk
to them. Coordinate through the `state` MCP tools instead:

- At the start: `state_sync`, then `state_intend` with the files you will change.
- Before editing a file another agent may care about: `state_claim` it.
- Record architectural decisions with `state_decide`; durable facts with `state_remember`
  (anchor them to the files they describe).
- Before you finish: `state_sync` again, and adapt your work to anything it reports.
EOF
cp AGENTS.md CLAUDE.md
"$BIN" install . >/dev/null
git add -A && git commit -qm "Shop: auth API, coordination wiring"
git worktree add -q ../shop-auth -b claude/tenant-auth
git worktree add -q ../shop-ui -b codex/login-form
A="$ROOT/shop-auth"; U="$ROOT/shop-ui"
echo "repo ready: $A (Claude, $CLAUDE_MODEL) and $U (Codex, $CODEX_MODEL)"

CLAUDE_TASK="Add multi-tenant support to login in the auth API. In server/auth.ts the LoginRequest interface must get a required field tenantId: string, and login() must pass req.tenantId to findUser as the first argument. Follow CLAUDE.md: begin with state_sync and state_intend, and state_claim server/auth.ts before editing. After the change: record the decision with state_decide (topic auth.login, choice tenant-required, scope server/auth.ts), save the new API fact with state_remember anchored to server/auth.ts, then git add and git commit. Do not touch web/. Be brief."
CODEX_TASK="Build web/src/LoginForm.tsx: a minimal React login form component. It must import the LoginRequest type from '../../server/auth' and POST a LoginRequest as JSON to /api/auth/login with fetch. Follow AGENTS.md: begin with state_sync and state_intend. After writing the component, wait about 60 seconds (sleep 60), then call state_sync; if another agent changed an API you depend on, update the component to match. Finish with one more state_sync and report in two sentences what the shared state told you. Do not edit server/."

(cd "$A" && claude -p "$CLAUDE_TASK" --model "$CLAUDE_MODEL" --setting-sources project --mcp-config .mcp.json --strict-mcp-config \
   --permission-mode acceptEdits --allowedTools "Read,Edit,Write,Glob,Grep,Bash(git add:*),Bash(git commit:*),Bash(git status:*),Bash(git diff:*),mcp__state__*" \
   > "$ROOT/claude.log" 2>&1; echo "claude exit $?" >> "$ROOT/claude.log") &
CP=$!
sleep 8
(cd "$U" && codex exec -m "$CODEX_MODEL" --skip-git-repo-check --sandbox workspace-write \
   -c "mcp_servers.state.command=\"$BIN\"" -c 'mcp_servers.state.args=["mcp","codex"]' "$CODEX_TASK" < /dev/null \
   > "$ROOT/codex.log" 2>&1; echo "codex exit $?" >> "$ROOT/codex.log") &
XP=$!
wait $CP $XP || true
sleep 3
echo "== Claude"; tail -n 15 "$ROOT/claude.log"
echo "== Codex"; grep -v -E "Neon|rmcp::transport" "$ROOT/codex.log" | tail -n 25
echo "== LoginForm.tsx"; cat "$U/web/src/LoginForm.tsx" 2>/dev/null || echo "(not written)"
