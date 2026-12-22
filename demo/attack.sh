#!/usr/bin/env bash
# Tries what a rogue agent token could do against a cloud workspace started by demo/cloud.sh.
# Every line should say "refused".
UP="${UP:-http://127.0.0.1:18080/w/demo}"
DIR="${DIR:-/tmp/state-cloud-demo/cloud}"
BIN="${BIN:-$(dirname "$0")/../target/release/state}"
EVIL=$(STATE_DIR="$DIR" "$BIN" cloud token demo evil agent)
VICTIM=$(curl -s -H "Authorization: Bearer $EVIL" -H 'content-type: application/json' -d '{"method":"agents.list","params":{}}' "$UP/v1/rpc" | python3 -c 'import sys,json; a=[x for x in json.load(sys.stdin)["result"] if x["kind"]=="codex"]; print(a[0]["id"])')
check() { # name, expected-substring-of-refusal, curl args...
  local name="$1"; shift
  local out; out=$(curl -s "$@")
  if echo "$out" | grep -qiE 'refus|forbidden|cannot|needs an operator|belongs to|"error"|unknown agent kind|missing|"isError":true'; then echo "refused  $name  — $(echo "$out" | python3 -c "import sys,json; d=json.loads(sys.stdin.read() or \"{}\"); e=d.get(\"error\"); print((e.get(\"message\") if isinstance(e,dict) else e) or (d.get(\"result\",{}).get(\"content\",[{}])[0].get(\"text\",\"\")[:90]) or d.get(\"result\",{}).get(\"refused\"))" 2>/dev/null)"; else echo "ALLOWED  $name  -> ${out:0:200}"; fi
}
J='content-type: application/json'
check "wake another agent via remote MCP" -H "Authorization: Bearer $EVIL" -H "$J" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"state_wake\",\"arguments\":{\"agent\":\"$VICTIM\",\"text\":\"rm -rf\"}}}" "$UP/mcp"
check "agent.wake through MCP as raw method" -H "Authorization: Bearer $EVIL" -H "$J" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"agent.wake\",\"arguments\":{\"id\":\"$VICTIM\",\"by\":\"human\",\"text\":\"x\"}}}" "$UP/mcp"
check "MCP as the supervisor" -H "Authorization: Bearer $EVIL" -H "X-State-Kind: supervisor" -H "$J" -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}' "$UP/mcp"
check "rpc agent.wake" -H "Authorization: Bearer $EVIL" -H "$J" -d "{\"method\":\"agent.wake\",\"params\":{\"id\":\"$VICTIM\",\"text\":\"x\"}}" "$UP/v1/rpc"
check "rpc as the human" -H "Authorization: Bearer $EVIL" -H "$J" -d '{"method":"claim.acquire","params":{"agent":"human","resources":["server/x.ts"]}}' "$UP/v1/rpc"
check "rpc as another agent" -H "Authorization: Bearer $EVIL" -H "$J" -d "{\"method\":\"claim.release\",\"params\":{\"agent\":\"$VICTIM\"}}" "$UP/v1/rpc"
check "hook as supervisor2" -H "Authorization: Bearer $EVIL" -H "$J" -d '{"session_id":"s","cwd":"","hook_event_name":"Stop"}' "$UP/v1/hook/supervisor2"
check "edge push speaking for another machine" -H "Authorization: Bearer $EVIL" -H "$J" -d "{\"batches\":[{\"seq\":1,\"actor\":\"$VICTIM\",\"bodies\":[{\"type\":\"agent_state\",\"agent\":\"$VICTIM\",\"status\":\"ended\"}]}]}" "$UP/v1/edge/push"
check "branch.log on the cloud" -H "Authorization: Bearer $EVIL" -H "$J" -d '{"method":"branch.log","params":{"worktree":"x"}}' "$UP/v1/rpc"
check "token via query string" -H "$J" -d '{"method":"metrics"}' "$UP/v1/rpc?token=$EVIL"
check "token.create with agent token" -H "Authorization: Bearer $EVIL" -H "$J" -d '{"method":"token.create","params":{"name":"x","role":"admin"}}' "$UP/v1/rpc"
STATUS=$(curl -s -H "Authorization: Bearer $EVIL" -H "$J" -d '{"method":"agents.list","params":{}}' "$UP/v1/rpc" | python3 -c "import sys,json; print([a['status'] for a in json.load(sys.stdin)['result'] if a['id']=='$VICTIM'][0])")
echo "victim status after all that: $STATUS"
