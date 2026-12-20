#!/bin/sh
# Prints one hash over every file the Rattle proofs are built from: the tracked files under
# verified/ except the Markdown and the receipt itself. tools/prove.sh writes it into
# verified/PROVED; the release workflow recomputes it and refuses a tag where the two differ.
set -eu
cd "$(dirname "$0")/.."
git ls-files -z verified | tr '\0' '\n' | grep -v '\.md$' | grep -v '^verified/PROVED$' | while IFS= read -r f; do
  printf '%s  %s\n' "$(sha256sum < "$f" | cut -d' ' -f1)" "$f"
done | sha256sum | cut -d' ' -f1
