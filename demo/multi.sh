#!/usr/bin/env bash
# One machine, two workspaces, three repositories: "shop" is shared with the team workspace,
# "lib" with an open-source workspace, "private" stays on the machine. One daemon routes every
# hook to the workspace its repository is shared with.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
BIN="${BIN:-$HERE/../target/release/state}"
WORK="${WORK:-/tmp/state-multi-demo}"
CPORT="${CPORT:-18090}"; MPORT="${MPORT:-17790}"
rm -rf "$WORK"; mkdir -p "$WORK"
pids=()
cleanup() { for p in "${pids[@]}"; do kill "$p" 2>/dev/null || true; done; wait 2>/dev/null || true; }
trap cleanup EXIT
export STATE_PUBLIC_URL="http://127.0.0.1:$CPORT"
C() { STATE_DIR="$WORK/cloud" "$BIN" "$@"; }
C cloud init team > "$WORK/team.txt"; C cloud init oss > "$WORK/oss.txt"
TEAM=$(awk '/^workspace/{print $2}' "$WORK/team.txt"); TEAM_ADMIN=$(awk '/^admin/{print $2}' "$WORK/team.txt")
OSS=$(awk '/^workspace/{print $2}' "$WORK/oss.txt"); OSS_ADMIN=$(awk '/^admin/{print $2}' "$WORK/oss.txt")
T1=$(C cloud token "$TEAM" mbp operator); T2=$(C cloud token "$OSS" mbp operator)
STATE_DIR="$WORK/cloud" PORT="$CPORT" "$BIN" serve --cloud 2> "$WORK/cloud.log" > /dev/null & pids+=($!)
for _ in $(seq 50); do curl -sf "http://127.0.0.1:$CPORT/healthz" >/dev/null && break; sleep 0.1; done

for r in shop lib private; do
  mkdir -p "$WORK/$r"; echo "export const $r = 1;" > "$WORK/$r/index.ts"
  git -C "$WORK/$r" init -q -b main; git -C "$WORK/$r" add .; git -C "$WORK/$r" -c user.email=t@t -c user.name=t commit -qm "$r"
done
# join each workspace from inside the repository to share
(cd "$WORK/shop" && STATE_DIR="$WORK/m" STATE_UP=1 "$BIN" join "http://127.0.0.1:$CPORT/w/$TEAM#token=$T1")
(cd "$WORK/lib" && STATE_DIR="$WORK/m" STATE_UP=1 "$BIN" join "http://127.0.0.1:$CPORT/w/$OSS#token=$T2")
STATE_DIR="$WORK/m" STATE_ADDR="127.0.0.1:$MPORT" "$BIN" serve 2> "$WORK/daemon.log" > /dev/null & pids+=($!)
for _ in $(seq 80); do curl -sf "http://127.0.0.1:$MPORT/v1/health" >/dev/null && break; sleep 0.1; done

hook() { # kind repo session
  printf '{"hook_event_name":"SessionStart","session_id":"%s","cwd":"%s"}' "$3" "$WORK/$2" | STATE_URL="http://127.0.0.1:$MPORT" "$BIN" hook "$1" > /dev/null
}
hook claude shop s1; hook codex lib s2; hook claude private s3
sleep 1.5
agents() { # url token
  curl -s -H "Authorization: Bearer $2" -H 'content-type: application/json' -H 'x-state: 1' -d '{"method":"state.snapshot","params":{}}' "$1/v1/rpc" \
    | python3 -c 'import sys,json; d=json.load(sys.stdin); d=d.get("result",d); print(" ".join(sorted(a["name"] for a in d["agents"])) or "-")'
}
team=$(agents "http://127.0.0.1:$CPORT/w/$TEAM" "$TEAM_ADMIN")
oss=$(agents "http://127.0.0.1:$CPORT/w/$OSS" "$OSS_ADMIN")
local=$(curl -s -H 'x-state: 1' -H 'x-state-workspace: local' -H 'content-type: application/json' -d '{"method":"state.snapshot","params":{}}' "http://127.0.0.1:$MPORT/v1/rpc" | python3 -c 'import sys,json; d=json.load(sys.stdin); d=d.get("result",d); print(" ".join(sorted(a["name"] for a in d["agents"])) or "-")')
printf 'team workspace:  %s\noss workspace:   %s\nthis machine:    %s\n' "$team" "$oss" "$local"
ok=1
[[ "$team" == *shop* && "$team" != *lib* && "$team" != *private* ]] || ok=0
[[ "$oss" == *lib* && "$oss" != *shop* && "$oss" != *private* ]] || ok=0
[[ "$local" == *private* && "$local" != *shop* && "$local" != *lib* ]] || ok=0
curl -s -H 'x-state: 1' -H 'content-type: application/json' -d '{"method":"workspaces"}' "http://127.0.0.1:$MPORT/v1/rpc" | python3 -c 'import sys,json; [print("  ", w["name"], w.get("projects") or "", "default" if w["default"] else "") for w in json.load(sys.stdin)["result"]]'
if [ $ok = 1 ]; then echo "PASS: every repository went to its own workspace"; else echo "FAIL"; tail -20 "$WORK/daemon.log"; exit 1; fi
