"""Team-run report for tools/swarm-team.sh: what the backlog looks like at the end, whether main
still passes its tests, how often pushes and rebases ran into each other, and whether any task
was done twice."""
import collections
import json
import os
import sqlite3
import subprocess
import sys
import tempfile

W, N = sys.argv[1], int(sys.argv[2])
db = sqlite3.connect(f"{W}/data/state.db")
status = {}
claimed_by = collections.defaultdict(set)
done_by = collections.Counter()
grab_fail = 0
for kind, actor, body in db.execute("SELECT kind, actor, body FROM events ORDER BY seq"):
    b = json.loads(body)
    if kind == "task_created":
        status[b["task"]["id"]] = b["task"]["status"]
    elif kind == "task_changed":
        if b.get("status"):
            status[b["id"]] = b["status"]
        if b.get("status") == "claimed" and b.get("assignee"):
            claimed_by[b["id"]].add(b["assignee"])
        if b.get("status") == "done":
            done_by[b.get("by") or actor] += 1
print("\nbacklog at the end:", dict(collections.Counter(status.values())))
print("tasks claimed by more than one agent over the run:", sum(1 for a in claimed_by.values() if len(a) > 1), "(a task can pass on when its first agent stops)")
print("agents that finished at least one task:", len(done_by), "of", N, "; most by one agent:", max(done_by.values(), default=0))

# what the agents ran into: rejected pushes, rebase conflicts, failing tests on the way
seen = collections.Counter()
for i in range(N):
    try:
        text = open(f"{W}/logs/real{i}.jsonl").read()
    except FileNotFoundError:
        continue
    for k, pat in [("push rejected", "[rejected]"), ("rebase conflict", "CONFLICT ("), ("test run failed", "# fail 1"), ("budget reached", "error_max_budget_usd")]:
        if pat in text:
            seen[k] += 1
print("agents that ran into:", dict(seen))

# main as it ended up
with tempfile.TemporaryDirectory() as d:
    subprocess.run(["git", "clone", "-q", f"{W}/origin.git", d], check=True)
    n = subprocess.run(["git", "-C", d, "rev-list", "--count", "HEAD"], capture_output=True, text=True).stdout.strip()
    t = subprocess.run(["npm", "test"], cwd=d, capture_output=True, text=True)
    tail = [l for l in t.stdout.splitlines() if l.startswith(("# tests", "# pass", "# fail"))]
    print(f"origin/main: {n} commits; npm test: {'passes' if t.returncode == 0 else 'FAILS'} ({', '.join(tail)})")
