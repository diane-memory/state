"""What an agent without hooks can count on, step by step and without a model (free): each probe
plays agents with labkit's `Session` (real hooks, real MCP server) and prints what State made of it.

  STATE_LAB_BIN=... python3 tools/lab/cases/mixed_probes.py --out DIR [--long]

One JSON line at the end: probe -> what happened. --long adds the 10-minute silence.
"""
import argparse
import json
import pathlib
import subprocess
import sys
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import Daemon, Session

GIT = "git config user.name {0} && git config user.email {0}@example.invalid"


def sh(cmd, cwd):
    subprocess.run(cmd, shell=True, cwd=cwd, check=True, capture_output=True, text=True)


class Team:
    """A bare origin, and per agent a clone and a session: a name ending in "-mcp" has no hooks."""

    def __init__(self, folder, names, env=None):
        self.W = folder
        (folder / "seed/src").mkdir(parents=True)
        (folder / "seed/migrations").mkdir()
        (folder / "seed/src/users.js").write_text("export function createUser({ name, email }) {\n  return { name, email };\n}\n\nexport function listUsers() {\n  return [];\n}\n")
        (folder / "seed/src/carts.js").write_text("import { createUser } from './users.js';\n\nexport function cartText() {\n  return createUser({ name: 'Ada', email: 'a' }).name;\n}\n")
        sh("git init -qb main && git add -A && git -c user.name=seed -c user.email=seed@example.invalid commit -qm seed && git clone -q --bare . ../origin.git", folder / "seed")
        self.d = Daemon(folder / "daemon", env=env)
        self.s = {}
        for n in names:
            sh(f"git clone -q origin.git {n} && cd {n} && {GIT.format(n)}", folder)
            hooks = not n.endswith("-mcp")
            self.s[n] = Session(folder / n, self.d.url, kind="claude" if hooks else "gemini", hooks=hooks)
            self.s[n].start("work on the shop") if hooks else self.s[n].mcp("state_sync")
        time.sleep(11)  # a clone is watched from the scanner's next full round (every 10 s) at the latest

    def told(self, name):
        """Everything State has said or will say to this agent, delivered or not."""
        ids = {b["agent"]: pathlib.Path(b["cwd"]).name for _, _, k, _, b in self.d.events() if k == "agent_seen"}
        return [(b["n"]["severity"], b["n"]["kind"], b["n"]["text"]) for _, _, k, _, b in self.d.events() if k == "notified" and ids[b["n"]["agent"]] == name]

    def events(self, kind):
        ids = {b["agent"]: pathlib.Path(b["cwd"]).name for _, _, k, _, b in self.d.events() if k == "agent_seen"}
        return [{**b, "agent": ids.get(b.get("agent"), b.get("agent"))} for _, _, k, _, b in self.d.events() if k == kind]


RENAME = "sed -i 's/name, email/fullName, email/g' src/users.js"
PAGED = "sed -i 's/listUsers()/listUsers({ limit = 20, offset = 0 } = {})/' src/users.js"


def pulled_commits(W):
    """One agent commits and pushes; another only pulls. Who does State say committed?"""
    t = Team(W, ["author", "puller-mcp"])
    a, p = t.s["author"], t.s["puller-mcp"]
    a.sh(RENAME); time.sleep(1); a.sh("git commit -qam 'rename name' && git push -q origin HEAD:main"); time.sleep(1.5)
    p.sh("git pull -q --rebase origin main"); time.sleep(1.5)
    text = t.d.human("digest", {"period": "hour", "format": "text"})["text"]
    return t, {"digest_of_the_puller": [l for l in text.splitlines() if "puller" in l]}


def mixed_authors(W):
    """Two agents change different exports of one file in their clones; a third uses the file. Does
    each notice say what its author did?"""
    t = Team(W, ["renames", "pages", "uses"])
    r, p, u = (t.s[n] for n in ("renames", "pages", "uses"))
    r.read("src/users.js"); p.read("src/users.js"); u.read("src/carts.js")
    r.edit("src/users.js", "name, email", "fullName, email", all=True); time.sleep(1)
    p.edit("src/users.js", "listUsers()", "listUsers(limit)"); time.sleep(1.5)
    return t, {"told_the_one_who_renamed": [x for x in t.told("renames") if x[1] == "contract_changed"]}


def optional_parameter(W):
    """listUsers() gains a parameter that may be left out: nobody's code has to change."""
    t = Team(W, ["pages", "uses"])
    t.s["uses"].edit("src/carts.js", "'Ada'", "'Bob'")
    t.s["pages"].edit("src/users.js", "listUsers()", "listUsers({ limit = 20, offset = 0 } = {})"); time.sleep(1)
    t.s["uses"].edit("src/carts.js", "'Bob'", "'Cy'"); time.sleep(1.5)
    return t, {"told": [x for x in t.told("uses") if x[1] in ("contract_changed", "check")], "conflicts_opened": sum(c["conflict"]["kind"] == "dependency" for c in t.events("conflict_opened"))}


def claimed_task(W):
    """Two agents claim a task that names src/carts.js and read what it imports; then src/users.js
    breaks. The one without hooks has told State of its work through the task only."""
    t = Team(W, ["breaks", "hooked", "plain-mcp"])
    for n in ("hooked", "plain-mcp"):
        t.d.human("task.create", {"title": f"carts for {n}", "detail": "x", "resources": ["src/carts.js"]})
        task = [b["task"]["id"] for b in t.events("task_created")][-1]
        t.s[n].mcp("state_task", {"action": "claim", "id": task})
        t.s[n].read("src/carts.js"); t.s[n].read("src/users.js")
    t.s["breaks"].edit("src/users.js", "name, email", "fullName, email", all=True); time.sleep(1.5)
    after_reading = {n: sum(x[1] == "contract_changed" for x in t.told(n)) for n in ("hooked", "plain-mcp")}
    t.s["plain-mcp"].mcp("state_intend", {"text": "carts", "resources": ["src/carts.js"]})
    said_later = sum(x[1] == "contract_changed" for x in t.told("plain-mcp"))
    t.s["plain-mcp"].edit("src/carts.js", "'Ada'", "'Bob'"); time.sleep(1.5)
    return t, {"told_after_reading": after_reading, "after_state_intend": said_later, "after_its_first_edit": sum(x[1] == "contract_changed" for x in t.told("plain-mcp"))}


def one_command(W):
    """An API change made, committed and pushed in one shell command, by an agent with and one
    without hooks. Is anyone who uses the file told?"""
    out = {}
    for who in ("hooked", "plain-mcp"):
        t = Team(W / who, [who, "uses"])
        t.s["uses"].edit("src/carts.js", "'Ada'", "'Bob'")
        t.s[who].sh(f"{RENAME} && git commit -qam 'rename' && git push -q origin HEAD:main"); time.sleep(3)
        out[who] = {"contract_changed": len(t.events("contract_changed")), "told": len([x for x in t.told("uses") if x[1] == "contract_changed"]), "write_events": [e["via"] for e in t.events("touched") if e["resource"].endswith("users.js") and e["action"] != "read"]}
        close(t) if who == "hooked" else None
    return t, out


def leases(W):
    """With a lease of 40 s, four agents hold a migration number and a task and stay at work for
    100 s: a step every 8 s (they read, run a test and call state_sync; "edits" also edits a file).
    Who keeps them? "no-lock" has hooks and holds only its task."""
    names = ["hooked", "plain-mcp", "edits-mcp", "no-lock"]
    t = Team(W, names, env={"STATE_LEASE_S": "40"})
    for i, n in enumerate(names):
        t.d.human("task.create", {"title": f"task of {n}", "detail": "x"})
        t.s[n].mcp("state_task", {"action": "claim", "id": [b["task"]["id"] for b in t.events("task_created")][-1]})
        n == "no-lock" or t.s[n].mcp("state_claim", {"resources": [f"migrations/000{i + 2}_*"], "reason": "mine"})
    said = {n: "" for n in names}
    for i in range(12):
        t.s["edits-mcp"].write("src/mine.js", f"export const step = {i};\n")
        for n in names:
            t.s[n].read("src/carts.js"); said[n] += t.s[n].sh("true") + t.s[n].mcp("state_sync")
        time.sleep(8)
    return t, {"locks_expired": [f"{e['resource'].split('/')[-1]}: {e['reason']}" for e in t.events("claim_released")], "tasks_reopened": [e["note"] for e in t.events("task_changed") if e.get("by") == "system"], "told": {n: [l for l in said[n].splitlines() if "lock" in l or "backlog" in l] for n in names}}


def ten_minutes(W):
    """An agent without hooks reads, thinks and tests for 10 minutes, then edits: whose edit is it?"""
    t = Team(W, ["plain-mcp", "hooked"])
    for _ in range(63):
        for s in t.s.values():
            s.sh("true"); s.mcp("state_sync")
        time.sleep(10)
    for s in t.s.values():
        s.edit("src/users.js", "name, email", "fullName, email", all=True)
    time.sleep(3)
    return t, {"credited_to": [(e["agent"], e["via"]) for e in t.events("touched") if e["action"] == "write"], "api_changes_by": [e["agent"] for e in t.events("contract_changed")]}


def close(t):
    for s in t.s.values():
        s.end()
    t.d.stop()


if __name__ == "__main__":
    a = argparse.ArgumentParser()
    a.add_argument("--out", required=True)
    a.add_argument("--long", action="store_true")
    a.add_argument("--only", help="one probe by name")
    o = a.parse_args()
    W = pathlib.Path(o.out).resolve()
    probes = [pulled_commits, mixed_authors, optional_parameter, claimed_task, one_command, leases] + ([ten_minutes] if o.long else [])
    res = {}
    for f in probes:
        if o.only and f.__name__ != o.only:
            continue
        t, res[f.__name__] = f(W / f.__name__)
        close(t)
        print(f.__name__, json.dumps(res[f.__name__], indent=1, ensure_ascii=False), file=sys.stderr)
    print(json.dumps(res, ensure_ascii=False))
