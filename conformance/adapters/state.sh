#!/usr/bin/env bash
# Start, stop or restart State's own server for the conformance suite (and its --restart-cmd).
#
#   conformance/adapters/state.sh start|stop|restart local|cloud
#
# Environment: STATE_BIN (default target/release/state), CONF_DIR (default target/conformance),
# LOCAL_PORT (17901), CLOUD_PORT (17902). Data, logs and pid files go to $CONF_DIR/<profile>*.
# The local server's operator key is $CONF_DIR/local/operator.token; the cloud workspace "conf"
# has its admin token in $CONF_DIR/cloud.admin, and a second workspace's token in
# $CONF_DIR/cloud.other (for AUTH-C1).
set -euo pipefail

cmd=${1:?usage: state.sh start|stop|restart local|cloud}
profile=${2:?usage: state.sh start|stop|restart local|cloud}
BIN=${STATE_BIN:-target/release/state}
DIR=${CONF_DIR:-target/conformance}
case $profile in
  local) port=${LOCAL_PORT:-17901}; health=/v1/health ;;
  cloud) port=${CLOUD_PORT:-17902}; health=/healthz ;;
  *) echo "unknown profile $profile" >&2; exit 2 ;;
esac
data=$DIR/$profile
pidf=$DIR/$profile.pid
base=http://127.0.0.1:$port
mkdir -p "$DIR"

up() {
  python3 - "$base$health" <<'EOF'
import sys, time, urllib.request
until = time.time() + 30
while time.time() < until:
    try:
        with urllib.request.urlopen(sys.argv[1], timeout=2) as r:
            if r.status == 200:
                sys.exit(0)
    except Exception:
        pass
    time.sleep(0.2)
sys.exit(1)
EOF
}

start() {
  if [ "$profile" = cloud ] && [ ! -s "$DIR/cloud.admin" ]; then
    STATE_DIR=$data STATE_PUBLIC_URL=$base "$BIN" cloud init conf | awk '/^admin/{print $2}' >"$DIR/cloud.admin"
    STATE_DIR=$data STATE_PUBLIC_URL=$base "$BIN" cloud init other | awk '/^admin/{print $2}' >"$DIR/cloud.other"
  fi
  STATE_DIR=$data STATE_ADDR=127.0.0.1:$port STATE_PUBLIC_URL=$base nohup "$BIN" serve --"$profile" >>"$DIR/$profile.log" 2>&1 &
  echo $! >"$pidf"
  if ! up; then
    echo "State ($profile) did not come up on $base; last log lines:" >&2
    tail -20 "$DIR/$profile.log" >&2
    exit 1
  fi
}

stop() {
  [ -f "$pidf" ] || return 0
  pid=$(cat "$pidf")
  if kill -0 "$pid" 2>/dev/null; then
    kill "$pid"
    for _ in $(seq 100); do
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.1
    done
    kill -0 "$pid" 2>/dev/null && kill -9 "$pid"
  fi
  rm -f "$pidf"
}

case $cmd in
  start) start ;;
  stop) stop ;;
  restart) stop; start ;;
  *) echo "unknown command $cmd" >&2; exit 2 ;;
esac
