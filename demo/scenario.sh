#!/usr/bin/env bash
# Deterministic MVP demonstration. Two agents (Claude Code and Codex) work in two git worktrees of
# one repository. Every step makes a real file change and sends the exact hook payload the agent
# would send; MCP tool calls go through the same RPC the MCP server uses. No tokens are spent.
#
#   demo/scenario.sh            # expects a daemon on $STATE_URL (default http://127.0.0.1:7777)
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
BIN="${BIN:-$HERE/../target/release/state}"
[ -x "$BIN" ] || BIN="$(command -v state)" || { echo "no state binary: cargo build --release, or install it" >&2; exit 1; }
ROOT="${ROOT:-/tmp/state-demo}"
export STATE_URL="${STATE_URL:-http://127.0.0.1:7777}"
# each agent may talk to its own daemon (demo/cloud.sh: two edges of one cloud workspace)
URL_CLAUDE="${URL_CLAUDE:-$STATE_URL}"; URL_CODEX="${URL_CODEX:-$STATE_URL}"
url_for() { case "$1" in *codex*) echo "$URL_CODEX";; *) echo "$URL_CLAUDE";; esac; }
PAUSE="${PAUSE:-0.6}"

bold() { printf '\n\033[1m%s\033[0m\n' "$*"; }
dim() { printf '\033[2m%s\033[0m\n' "$*"; }
says() { # what the agent sees in its context, if anything
  local who="$1" out="$2"
  if [ -n "$out" ]; then
    printf '\033[36m  %s sees:\033[0m\n' "$who"
    printf '%s' "$out" | python3 -c 'import sys,json
d=sys.stdin.read()
try:
  o=json.loads(d)["hookSpecificOutput"]
  print("\n".join("    "+l for l in (o.get("additionalContext") or o.get("permissionDecisionReason","")).splitlines()))
except Exception: print("    "+d)'
  fi
}
hook() { # kind session cwd json-fields (with @A@ / @U@ standing for the two worktrees)
  local kind="$1" sid="$2" cwd="$3" body="$4"
  body="${body//@A@/$A}"; body="${body//@U@/$U}"
  printf '{"session_id":"%s","cwd":"%s","transcript_path":"",%s}' "$sid" "$cwd" "$body" | STATE_URL="$(url_for "$kind")" "$BIN" hook "$kind"
}
rpc() { STATE_URL="$(url_for "${2:-}")" "$BIN" rpc "$@"; }
sleep_() { sleep "$PAUSE"; }

CLAUDE_SID="9f1c2b7e-claude-session-2"
CODEX_SID="0199a1f0-codex-session-1"
OLD_SID="5d0e44aa-claude-session-1"

bold "0. A repository with two worktrees"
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
echo "# shop" > README.md
echo "export const App = () => null;" > web/src/main.tsx
git add . && git commit -qm "Initial shop: auth API"
if [ -n "${CLONES:-}" ]; then
  # two machines: each has its own clone of the repository (demo/cloud.sh)
  mkdir -p "$ROOT/laptop" "$ROOT/devbox"
  git clone -q "$ROOT/shop" "$ROOT/laptop/shop"; git clone -q "$ROOT/shop" "$ROOT/devbox/shop"
  (cd "$ROOT/laptop/shop" && git worktree add -q ../shop-auth -b claude/tenant-auth)
  (cd "$ROOT/devbox/shop" && git worktree add -q ../shop-ui -b codex/login-form)
  A="$ROOT/laptop/shop-auth"; U="$ROOT/devbox/shop-ui"
else
  git worktree add -q ../shop-auth -b claude/tenant-auth
  git worktree add -q ../shop-ui -b codex/login-form
  A="$ROOT/shop-auth"; U="$ROOT/shop-ui"
fi
dim "  $A  (claude/tenant-auth)"
dim "  $U  (codex/login-form)"

bold "1. Yesterday: a Claude session records a decision and a fact, then ends"
hook claude "$OLD_SID" "$A" '"hook_event_name":"SessionStart","source":"startup"' >/dev/null
rpc decision.record "{\"kind\":\"claude\",\"cwd\":\"$A\",\"title\":\"Sessions are opaque tokens with a 1h TTL\",\"rationale\":\"Revocable server-side; no JWT key rotation to manage\",\"topic\":\"auth.session\",\"choice\":\"opaque-token\",\"scope\":[\"server/sessions.ts\"]}" >/dev/null
rpc memory.remember "{\"kind\":\"claude\",\"cwd\":\"$A\",\"title\":\"Login API takes email and password\",\"body\":\"POST /api/auth/login accepts {email, password} (LoginRequest in server/auth.ts) and returns a Session.\",\"keywords\":[\"login\",\"auth\",\"api\"],\"anchors\":[\"server/auth.ts\"]}" >/dev/null
hook claude "$OLD_SID" "$A" '"hook_event_name":"SessionEnd","reason":"exit"' >/dev/null
dim "  decision + note stored; session ended"
sleep_

bold "2. Today: Claude starts in shop-auth — knowledge from the last session is there"
says "Claude" "$(hook claude "$CLAUDE_SID" "$A" '"hook_event_name":"SessionStart","source":"startup"')"
hook claude "$CLAUDE_SID" "$A" '"hook_event_name":"UserPromptSubmit","prompt":"Add multi-tenant support to the auth API: login must require a tenantId (server/auth.ts)."' >/dev/null
sleep_

bold "3. Codex starts in shop-ui — it discovers Claude and its intention"
says "Codex" "$(hook codex "$CODEX_SID" "$U" '"hook_event_name":"SessionStart","source":"startup"')"
hook codex "$CODEX_SID" "$U" '"hook_event_name":"UserPromptSubmit","prompt":"Build web/src/LoginForm.tsx: a login form that calls /api/auth/login."' >/dev/null
sleep_

bold "4. Codex reads the auth API and builds the form against it"
hook codex "$CODEX_SID" "$U" '"hook_event_name":"PostToolUse","tool_name":"Bash","tool_use_id":"cx1","tool_input":{"command":["bash","-lc","sed -n 1,40p server/auth.ts"]},"tool_response":{"exit_code":0}' >/dev/null
cat > "$U/web/src/LoginForm.tsx" <<'EOF'
import type { LoginRequest } from '../../server/auth';

export function LoginForm() {
  async function submit(email: string, password: string) {
    const body: LoginRequest = { email, password };
    const res = await fetch('/api/auth/login', { method: 'POST', body: JSON.stringify(body) });
    return res.json();
  }
  return null;
}
EOF
says "Codex" "$(hook codex "$CODEX_SID" "$U" '"hook_event_name":"PostToolUse","tool_name":"apply_patch","tool_use_id":"cx2","tool_input":{"input":"*** Begin Patch\n*** Add File: web/src/LoginForm.tsx\n*** End Patch"},"tool_response":{"exit_code":0}')"
rpc deps.of "{\"kind\":\"codex\",\"cwd\":\"$U\",\"resource\":\"web/src/LoginForm.tsx\"}" | python3 -c 'import sys,json; d=json.load(sys.stdin); print("  dependency graph: LoginForm.tsx ->", ", ".join("%s (%s)" % (x["resource"].split("/",1)[1], x["via"]) for x in d["depends_on"]))'
sleep_

bold "5. Claude claims server/auth.ts and changes the login contract"
rpc claim.acquire "{\"kind\":\"claude\",\"cwd\":\"$A\",\"resources\":[\"server/auth.ts\"],\"mode\":\"exclusive\",\"reason\":\"adding tenantId to login\"}" | python3 -c 'import sys,json; d=json.load(sys.stdin); print("  claim granted:", d["granted"], d.get("claims"))'
python3 - "$A/server/auth.ts" <<'EOF'
import sys; p=sys.argv[1]; s=open(p).read()
s=s.replace("  password: string;\n}", "  password: string;\n  tenantId: string;\n}")
s=s.replace("findUser(req.email, req.password)", "findUser(req.tenantId, req.email, req.password)")
open(p,"w").write(s)
EOF
says "Claude" "$(hook claude "$CLAUDE_SID" "$A" '"hook_event_name":"PostToolUse","tool_name":"Edit","tool_use_id":"cl1","tool_input":{"file_path":"@A@/server/auth.ts","old_string":"password: string;","new_string":"password: string;\n  tenantId: string;"},"tool_response":{"success":true}')"
rpc decision.record "{\"kind\":\"claude\",\"cwd\":\"$A\",\"title\":\"Login requires tenantId; users are scoped per tenant\",\"rationale\":\"Multi-tenancy: the same email may exist in several tenants\",\"topic\":\"auth.login\",\"choice\":\"tenant-required\",\"scope\":[\"server/auth.ts\"]}" >/dev/null
rpc memory.remember "{\"kind\":\"claude\",\"cwd\":\"$A\",\"title\":\"Login API requires tenantId\",\"body\":\"POST /api/auth/login accepts {email, password, tenantId}; LoginRequest in server/auth.ts.\",\"keywords\":[\"login\",\"tenant\"],\"anchors\":[\"server/auth.ts\"]}" >/dev/null
dim "  decision + new note recorded"
sleep_

bold "6. Codex runs its tests: news that is not about this step waits"
says "Codex" "$(hook codex "$CODEX_SID" "$U" '"hook_event_name":"PostToolUse","tool_name":"Bash","tool_use_id":"cx3","tool_input":{"command":["bash","-lc","npm run typecheck"]},"tool_response":{"exit_code":0}')"
sleep_

bold "7. Codex goes to patch server/auth.ts: this step carries the change. No message was sent between agents"
says "Codex" "$(hook codex "$CODEX_SID" "$U" '"hook_event_name":"PreToolUse","tool_name":"apply_patch","tool_use_id":"cx4","tool_input":{"input":"*** Begin Patch\n*** Update File: server/auth.ts\n*** End Patch"}')"
sleep_

bold "8. Codex adapts the form instead; the dependency conflict closes itself"
python3 - "$U/web/src/LoginForm.tsx" <<'EOF'
import sys; p=sys.argv[1]; s=open(p).read()
s=s.replace("submit(email: string, password: string)", "submit(tenantId: string, email: string, password: string)")
s=s.replace("{ email, password }", "{ email, password, tenantId }")
open(p,"w").write(s)
EOF
hook codex "$CODEX_SID" "$U" '"hook_event_name":"PostToolUse","tool_name":"apply_patch","tool_use_id":"cx5","tool_input":{"input":"*** Begin Patch\n*** Update File: web/src/LoginForm.tsx\n*** End Patch"},"tool_response":{"exit_code":0}' >/dev/null
[ "$URL_CLAUDE" != "$URL_CODEX" ] && sleep 0.3  # across machines: let the cloud's answer reach the edge
rpc state.snapshot '{}' | python3 -c 'import sys,json; d=json.load(sys.stdin)
for c in d["conflicts"]: print("  conflict %(id)s [%(status)s] %(title)s" % c + (" — " + c["resolution"] if c.get("resolution") else ""))'
sleep_

bold "9. Claude commits and hands off follow-up work through a task; Codex claims it atomically"
(cd "$A" && git add -A && git commit -qm "auth: require tenantId on login")
hook claude "$CLAUDE_SID" "$A" '"hook_event_name":"PostToolUse","tool_name":"Bash","tool_use_id":"cl2","tool_input":{"command":"git commit -am \"auth: require tenantId on login\""},"tool_response":{"exit_code":0}' >/dev/null
T=$(rpc task.create "{\"kind\":\"claude\",\"cwd\":\"$A\",\"title\":\"Add a tenant picker to LoginForm\",\"resources\":[\"web/src/LoginForm.tsx\"]}" | python3 -c 'import sys,json; print(json.load(sys.stdin)["id"])')
rpc task.claim "{\"kind\":\"codex\",\"cwd\":\"$U\",\"id\":\"$T\"}" | python3 -c 'import sys,json; print("  codex claims task:", json.load(sys.stdin))'
rpc task.claim "{\"kind\":\"claude\",\"cwd\":\"$A\",\"id\":\"$T\"}" | python3 -c 'import sys,json; print("  claude tries too:  ", json.load(sys.stdin))'
rpc claim.release "{\"kind\":\"claude\",\"cwd\":\"$A\"}" >/dev/null
hook claude "$CLAUDE_SID" "$A" '"hook_event_name":"Stop"' >/dev/null
sleep 2.5

bold "10. What a third agent would learn by asking — knowledge with provenance and invalidation"
rpc memory.recall '{"query":"what does the login api accept"}' | python3 -c 'import sys,json; d=json.load(sys.stdin)
for m in d["memories"]: print("  %(id)s [%(status)s] %(title)s" % m + ("  (" + m["why_stale"] + ")" if m.get("why_stale") else ""))
for x in d["decisions"]: print("  %(id)s decision: %(title)s" % x)'

bold "Done. Open the dashboard: ${DASHBOARD:-$STATE_URL}"
