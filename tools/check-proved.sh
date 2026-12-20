#!/bin/sh
# Fails when the Rattle proofs have changed since they were last checked: the hash of verified/'s
# sources must equal the one tools/prove.sh recorded in verified/PROVED. Runs anywhere (CI, a Mac);
# it checks the receipt, not the proofs.
set -eu
cd "$(dirname "$0")/.."
[ -f verified/PROVED ] || { echo "verified/PROVED is missing: run tools/prove.sh on x86-64 Linux and commit it" >&2; exit 1; }
want=$(sed -n 's/^sources=//p' verified/PROVED)
got=$(tools/proof-sources.sh)
if [ "$want" != "$got" ]; then
  echo "The Rattle proofs changed since they were last checked (verified/PROVED has $want, verified/ is now $got)." >&2
  echo "Run tools/prove.sh on the x86-64 Linux machine and commit verified/PROVED (RELEASING.md)." >&2
  exit 1
fi
echo "proofs: checked $(sed -n 's/^date=//p' verified/PROVED) with Rattle $(sed -n 's/^rattle=//p' verified/PROVED | cut -c1-9)"
