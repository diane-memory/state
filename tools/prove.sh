#!/usr/bin/env bash
# Rechecks every Rattle proof in verified/ and, if all pass, writes verified/PROVED: the hash of
# the proofs' sources, the Rattle commit and binary, and the date. Run it before every release
# whose verified/ changed (the release workflow refuses the release otherwise), and commit PROVED.
#
#   tools/prove.sh                     # Rattle in ~/Projects/rattle-work/rattle
#   RATTLE_DIR=/path/to/rattle tools/prove.sh
#
# Rattle runs only on x86-64 Linux (ELF output, AVX2) and its bootstrap needs 32 GB of memory, so
# this can't run on a Mac or on GitHub's standard runners. Setting Rattle up once:
#   git clone https://github.com/anthropics/rattle ~/Projects/rattle-work/rattle
#   cd ~/Projects/rattle-work/rattle && git checkout <commit in verified/RATTLE>
#   (cd antt && rustup target add x86_64-unknown-linux-musl) && cd rattle && ./bootstrap.sh
# The bootstrap took 1 h 37 min on 24 cores; Bazelisk must be installed as `bazel`.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
RATTLE_DIR=${RATTLE_DIR:-$HOME/Projects/rattle-work/rattle}
PIN=$(sed -n 's/^commit=//p' "$ROOT/verified/RATTLE")
die() { echo "prove: $*" >&2; exit 1; }

[ "$(uname -s)-$(uname -m)" = Linux-x86_64 ] || die "Rattle runs only on x86-64 Linux; run this on the Linux machine"
grep -q avx2 /proc/cpuinfo || die "Rattle needs a CPU with AVX2"
command -v bazel >/dev/null || die "Bazelisk is not installed as \`bazel\`"
[ -d "$RATTLE_DIR/.git" ] || die "no Rattle checkout in $RATTLE_DIR (see the top of this script)"
HEAD=$(git -C "$RATTLE_DIR" rev-parse HEAD)
[ "$HEAD" = "$PIN" ] || die "Rattle in $RATTLE_DIR is at $HEAD, verified/RATTLE pins $PIN: check it out and bootstrap again"
BIN="$RATTLE_DIR/rattle/build/rattle"
[ -x "$BIN" ] || die "$BIN is missing: run ./bootstrap.sh in $RATTLE_DIR/rattle"
NEW=$(git -C "$ROOT" ls-files --others --exclude-standard -- verified)
[ -z "$NEW" ] || die "untracked files in verified/ would be left out of the receipt; git add them first: $NEW"
if [ -n "$(git -C "$ROOT" status --porcelain -- verified src)" ]; then
  echo "prove: note: verified/ or src/ has uncommitted changes; the receipt covers the files as they are now" >&2
fi

LOG=$(mktemp)
trap 'rm -f "$LOG"' EXIT
check() {  # check FOLDER TARGET...
  local dir=$1; shift
  printf 'common --override_module=rattle=%s\n' "$RATTLE_DIR/rattle" > "$ROOT/$dir/user.bazelrc"
  echo "== $dir: bazel build $*"
  if ! (cd "$ROOT/$dir" && bazel build "$@") > "$LOG" 2>&1; then
    tail -40 "$LOG"
    die "a proof in $dir did not check"
  fi
  # a passing build prints nothing about its proofs but the axioms it uses; these crates allow none
  if grep -qi 'axiom' "$LOG"; then
    grep -i 'axiom' "$LOG"
    die "$dir uses an axiom"
  fi
}
check verified/locks //:locks //as_is //compare
check verified/guarantees //isolation //locktable //routing //families //identities //pushing //tasks //deadlocks //waking //redaction //words //changes

echo "== State: the proved copies are State's code, and Rust and Rattle agree"
(cd "$ROOT" && cargo test --release --locked -q rattle_copy_is_verbatim) > "$LOG" 2>&1 || { tail -30 "$LOG"; die "a proved copy differs from State's code"; }
(cd "$ROOT" && STATE_RATTLE_LOCKS="$ROOT/verified/locks/bazel-bin/compare/compare" cargo test --release --locked -q rattle_agrees -- --ignored) > "$LOG" 2>&1 || { tail -30 "$LOG"; die "the Rust and Rattle builds disagree"; }

cat > "$ROOT/verified/PROVED" <<EOF
# Written by tools/prove.sh after every proof in verified/ checked with no axioms. The release
# workflow (tools/check-proved.sh) refuses a release whose verified/ sources no longer hash to this.
sources=$("$ROOT/tools/proof-sources.sh")
rattle=$PIN
rattle_binary=$(sha256sum "$BIN" | cut -d' ' -f1)
date=$(date -u +%Y-%m-%dT%H:%MZ)
EOF
echo "proofs: all checked; verified/PROVED written. Commit it."
