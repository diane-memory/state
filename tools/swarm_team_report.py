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
MODE = sys.argv[3] if len(sys.argv) > 3 else "state"


def results():
    """Each agent's final result line from its transcript."""
    for i in range(N):
        try:
            lines = [l for l in open(f"{W}/logs/real{i}.jsonl") if '"type":"result"' in l]
        except FileNotFoundError:
            continue
        if lines:
            yield i, json.loads(lines[-1])


def backlog_without_state():
    """The control run: statuses from BACKLOG.md on main, and from each agent's own edits to it
    the tasks it tried to take and to finish (two agents can both write "taken" while only one
    push lands)."""
    import re
    cost = sum(r.get("total_cost_usd", 0) for _, r in results())
    print(f"\ntotal cost of the agents: ${cost:.2f}")
    with tempfile.TemporaryDirectory() as d:
        subprocess.run(["git", "clone", "-q", f"{W}/origin.git", d], check=True)
        text = open(f"{d}/BACKLOG.md").read()
    status = dict(re.findall(r"^## (T\d{3}) .*?\n\nstatus: ([^\n]*)", text, re.M | re.S))
    kinds = collections.Counter(("done" if v.startswith("done") else "taken" if v.startswith("taken") else v) for v in status.values())
    print("backlog at the end (BACKLOG.md on main):", dict(kinds))
    # every claim an agent made is a commit in its own clone, kept by the reflog even when its
    # push was rejected and rebased away: read BACKLOG.md's history there
    took, finished = collections.defaultdict(set), collections.defaultdict(set)
    for i in range(N):
        log = subprocess.run(["git", "-C", f"{W}/real/r{i}", "log", "--all", "--reflog", "-p", "-U3", "--format=format:commit", "--", "BACKLOG.md"], capture_output=True, text=True).stdout
        task = None
        for line in log.splitlines():
            body = line[1:] if line[:1] in " +-" else line
            if body.startswith("## T"):
                task = body[3:7]
            elif line.startswith("+status: ") and task:
                st = line[len("+status: "):].strip()
                if st == f"taken by r{i}":
                    took[task].add(i)
                elif st == f"done by r{i}":
                    finished[task].add(i)
            elif line.startswith("@@") or line == "commit":
                task = None
    print("tasks taken by more than one agent:", sum(1 for a in took.values() if len(a) > 1))
    print("tasks marked done by more than one agent:", sum(1 for a in finished.values() if len(a) > 1))
    print("agents that marked at least one task done:", len({a for s in finished.values() for a in s}), "of", N)


if MODE == "none":
    backlog_without_state()
    db = None
else:
    db = sqlite3.connect(f"{W}/data/state.db")
status = {}
claimed_by = collections.defaultdict(set)
done_by = collections.Counter()
grab_fail = 0
for kind, actor, body in (db.execute("SELECT kind, actor, body FROM events ORDER BY seq") if db else []):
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
if db:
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
