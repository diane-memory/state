#!/usr/bin/env bash
# The edge's outbox survives a crash: the cloud is down, the edge keeps taking hooks, the edge is
# killed with SIGKILL; after both come back, every queued step reaches the cloud exactly once.
set -u
BIN="${BIN:-$(cd "$(dirname "$0")/.." && pwd)/target/release/state}"
W="${W:-/tmp/state-outbox-test}"; rm -rf "$W"; mkdir -p "$W/repo"
CP=18081; EP=17781; U="http://127.0.0.1:$CP"
cloud() { STATE_DIR="$W/cloud" PORT=$CP "$BIN" serve --cloud >/dev/null 2>>"$W/cloud.log" & echo $!; }
up() { for _ in $(seq 50); do curl -sf "$1" >/dev/null && return 0; sleep 0.1; done; return 1; }
STATE_DIR="$W/cloud" "$BIN" cloud init killtest > "$W/init.txt"; ADMIN=$(awk '/^admin/{print $2}' "$W/init.txt")
TOK=$(STATE_DIR="$W/cloud" "$BIN" cloud token killtest laptop agent)
C=$(cloud); up "$U/healthz"
edge() { STATE_DIR="$W/edge" STATE_ADDR=127.0.0.1:$EP "$BIN" serve --upstream "$U/w/killtest" --token "$TOK" >/dev/null 2>>"$W/edge.log" & echo $!; }
E=$(edge); up "http://127.0.0.1:$EP/v1/health"
hook() { printf '{"session_id":"kill-test","cwd":"%s","transcript_path":"","hook_event_name":"UserPromptSubmit","prompt":"%s"}' "$W/repo" "$1" | STATE_URL="http://127.0.0.1:$EP" "$BIN" hook claude >/dev/null; }
count() { curl -s -H "Authorization: Bearer $ADMIN" -H 'content-type: application/json' -d '{"method":"events","params":{"limit":500}}' "$U/w/killtest/v1/rpc" | python3 -c "import sys,json; d=json.load(sys.stdin)['result']; d=d if isinstance(d,list) else d.get('events',[]); print(sum(1 for e in d if '$1' in json.dumps(e)))"; }
hook "marker-before"; sleep 1
echo "before outage, cloud has marker-before: $(count marker-before)"
kill $C; wait $C 2>/dev/null
for i in 1 2 3; do hook "marker-during-$i"; done
sleep 0.5
echo "queued on disk while the cloud is down: $(sqlite3 "$W"/edge/edge/*/outbox.db 'select count(*) from outbox' 2>/dev/null)"
kill -9 $E; wait $E 2>/dev/null
C=$(cloud); up "$U/healthz"
E=$(edge); up "http://127.0.0.1:$EP/v1/health"
sleep 3
ok=1
for i in 1 2 3; do n=$(count "marker-during-$i"); echo "marker-during-$i arrived $n time(s)"; [ "$n" = 1 ] || ok=0; done
echo "left on disk after delivery: $(sqlite3 "$W"/edge/edge/*/outbox.db 'select count(*) from outbox' 2>/dev/null)"
grep "from the last run" "$W/edge.log" | tail -1
kill $C $E 2>/dev/null; wait 2>/dev/null
[ $ok = 1 ] && echo "PASS" || { echo "FAIL"; exit 1; }
