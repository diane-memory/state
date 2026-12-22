"""What the contracts case (contracts.py) ran into, each as a few scripted steps: real hooks, real MCP
server, no model, no money. Agents work in clones of one repository, all on main.

  STATE_LAB_BIN=... python3 tools/lab/cases/contracts_repros.py --out DIR

Prints one JSON line per case: {"case", "ok" (State behaved), "saw"}, and how many are ok.
"""
import argparse
import json
import pathlib
import shutil
import subprocess
import sys
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import Daemon, Session

STORE = "const rows = new Map();\n\nexport function create(d) {\n  rows.set(d.id, d);\n}\n\nexport function list() {\n  return [...rows.values()];\n}\n"
ROUTES = "import * as store from './store.js';\n\nexport function mountUsers(router) {\n  router.get('/api/users', (req, res) => send(res, 200, store.list()));\n}\n"
RESULTS = []


def git(cwd, *args):
    p = subprocess.run(["git", "-c", "core.editor=true", *args], cwd=cwd, capture_output=True, text=True)
    return p.stdout + p.stderr


class Team:
    """A daemon, a bare origin and one clone and session per name."""

    def __init__(self, folder, names):
        self.d = Daemon(folder / "daemon")
        seed = folder / "seed"
        for path, text in {"src/users/store.js": STORE, "src/users/routes.js": ROUTES, "migrations/0001_init.js": "export function up() {}\n"}.items():
            (seed / path).parent.mkdir(parents=True, exist_ok=True)
            (seed / path).write_text(text)
        git(seed, "init", "-qb", "main"), git(seed, "add", "-A")
        git(seed, "-c", "user.name=lab", "-c", "user.email=lab@example.invalid", "commit", "-qm", "seed")
        git(folder, "clone", "-q", "--bare", "seed", "origin.git")
        self.a = {}
        for n in names:
            git(folder, "clone", "-q", "origin.git", n)
            git(folder / n, "config", "user.name", n), git(folder / n, "config", "user.email", f"{n}@example.invalid")
            self.a[n] = Session(folder / n, self.d.url, shell_env={"HOME": str(folder)})
            self.a[n].start(f"work as {n}")
        self.scanned(len(names))

    def scanned(self, n=0):
        """Waits until State has looked at every clone (and then once more after a change)."""
        time.sleep(0.6)
        for _ in range(50):
            if len({e[4]["wt"]["path"] for e in self.d.events() if e[2] == "worktree_state"}) >= n:
                return
            time.sleep(0.1)

    def add(self, who, export):
        """The agent adds an exported function to the users store."""
        return self.a[who].edit("src/users/store.js", "export function list", f"export function {export}(id) {{\n  return rows.{export}(id);\n}}\n\nexport function list")

    def push(self, who):
        return self.a[who].sh(f"git add -A && git commit -qm 'work of {who}' && git pull -q --rebase origin main && git push -q origin HEAD:main")

    def told(self, who):
        """Everything waiting for the agent."""
        return self.a[who].mcp("state_sync")


def case(name, agents):
    def wrap(fn):
        def go(root):
            folder = root / name
            folder.mkdir()
            t = Team(folder, agents)
            try:
                ok, saw = fn(t)
            finally:
                for s in t.a.values():
                    s.end()
                t.d.stop()
            RESULTS.append(ok)
            print(json.dumps({"case": name, "ok": bool(ok), "saw": saw[:420]}), flush=True)
        CASES.append(go)
        return fn
    return wrap


CASES = []


@case("an_addition_is_not_a_removal", ["ann", "bob"])
def _(t):
    t.a["bob"].read("src/users/store.js")
    t.add("ann", "remove"), t.push("ann")
    t.a["ann"].read("src/users/routes.js")
    t.told("ann")
    t.add("bob", "update")  # bob has not pulled: his copy never had remove()
    news = t.told("ann")
    return "removed" not in news, news


@case("a_merged_addition_leaves_no_problem_open", ["ann", "bob"])
def _(t):
    t.a["bob"].read("src/users/store.js")
    t.add("ann", "remove"), t.push("ann")
    t.a["ann"].read("src/users/routes.js")
    t.a["bob"].write("src/users/store.js", STORE + "\nexport function update(id) {}\n")
    t.push("bob")
    t.a["ann"].sh("git pull -q --rebase origin main"), t.a["bob"].sh("git pull -q --rebase origin main")
    t.a["ann"].edit("src/users/routes.js", "export function mount", "// every copy is the same now\nexport function mount")
    t.scanned()
    opened = {e[4]["conflict"]["id"]: e[4]["conflict"]["title"] for e in t.d.events() if e[2] == "conflict_opened"}
    for e in t.d.events():
        if e[2] == "conflict_resolved":
            opened.pop(e[4]["id"], None)
    return not opened, json.dumps(opened)


@case("a_rebase_is_not_another_branch", ["ann", "bob", "cid"])
def _(t):
    t.add("ann", "remove"), t.push("ann")
    t.add("bob", "update")
    t.a["bob"].sh("git commit -qam update; git pull --rebase origin main")  # stops on a conflict
    t.scanned()
    t.a["bob"].read("src/users/store.js")
    out = t.add("cid", "find") + t.told("cid")
    return "another branch" not in out and "other branches" not in out, out[out.find("[state]"):]


@case("a_half_merged_file_removes_nothing", ["ann", "bob", "cid"])
def _(t):
    for who, n in (("ann", 100), ("bob", 200)):
        t.a[who].edit("src/users/routes.js", "import * as store from './store.js';\n\nexport", f"import * as store from './store.js';\n\nconst MAX = {n};\n\nexport")
    t.a["cid"].read("src/users/routes.js")
    t.push("ann")
    t.a["bob"].sh("git commit -qam max; git pull --rebase origin main")
    # bob resolves the conflict in two edits, as agents do; after the first the file does not parse
    bob = t.a["bob"]
    bob.edit("src/users/routes.js", "<<<<<<< HEAD\nconst MAX = 100;\n=======\n", "function limit(q) {\n")
    news = t.told("cid")
    return "removed" not in news, news


@case("a_claimed_migration_number_is_taken", ["ann", "bob"])
def _(t):
    first = t.a["ann"].mcp("state_claim", {"resources": ["migrations/0002"], "reason": "number 0002", "format": "json"})
    second = t.a["bob"].mcp("state_claim", {"resources": ["migrations/0002_b.js"], "reason": "number 0002", "format": "json"})
    return '"granted":true' in first and '"granted":true' not in second, second


@case("editing_a_migration_is_not_creating_one", ["ann", "bob", "cid"])
def _(t):
    t.a["ann"].write("migrations/0002_a.js", "export function up() {}\n"), t.push("ann")
    t.a["bob"].write("migrations/0002_b.js", "export function up() {}\n")
    t.a["bob"].sh("git pull -q --rebase origin main; git mv -f migrations/0002_b.js migrations/0003_b.js || mv migrations/0002_b.js migrations/0003_b.js")
    t.push("bob"), t.told("bob")
    t.a["cid"].sh("git pull -q --rebase origin main")
    out = t.a["cid"].edit("migrations/0002_a.js", "up() {}", "up(stores) {}") + t.told("cid")
    return "Renumber" not in out, out


@case("the_task_list_says_what_can_be_claimed", ["ann", "bob"])
def _(t):
    tid = json.loads(t.a["ann"].mcp("state_task", {"action": "create", "title": "One error shape", "format": "json"}).split("\n")[0])["id"]
    t.a["bob"].mcp("state_task", {"action": "list"})
    t.a["ann"].mcp("state_task", {"action": "claim", "id": tid})
    refused = t.a["bob"].mcp("state_task", {"action": "claim", "id": tid, "format": "json"})
    t.a["ann"].mcp("state_task", {"action": "update", "id": tid, "status": "open"})
    out = t.a["bob"].mcp("state_task", {"action": "list", "wait_s": 5})  # returns at once: it can be claimed
    return '"claimed":false' in refused and tid in out, out


@case("a_task_can_be_given_back", ["ann"])
def _(t):
    tid = json.loads(t.a["ann"].mcp("state_task", {"action": "create", "title": "One error shape", "format": "json"}).split("\n")[0])["id"]
    t.a["ann"].mcp("state_task", {"action": "claim", "id": tid})
    out = [t.a["ann"].mcp("state_release", {"ids": [tid]}), t.a["ann"].mcp("state_task", {"action": "release", "id": tid})]  # both tried by agents
    return any("open" in o for o in out) or t.d.human("task.list")[0]["status"] == "open", " | ".join(out)


@case("a_report_with_a_message_is_recorded", ["ann", "bob"])
def _(t):
    out = t.a["ann"].mcp("state_report", {"message": "t3 done: name is fullName now"})
    kept = any("fullName now" in json.dumps(e[4]) for e in t.d.events())
    return kept and "Workspace v" not in out, out


@case("a_claim_does_not_say_the_news_twice", ["ann", "bob"])
def _(t):
    t.a["bob"].read("src/users/store.js"), t.a["bob"].read("src/users/routes.js")
    t.add("ann", "remove")
    out = t.a["bob"].mcp("state_claim", {"resources": ["migrations/0002_b.js"]})
    return out.count("changed the public API") <= 1, out


@case("a_decision_keeps_its_text", ["ann", "bob"])
def _(t):
    t.a["ann"].mcp("state_decide", {"title": "Timestamps on every record", "text": "every update must set updatedAt"})
    out = t.told("bob")
    return "updatedAt" in out, out


@case("the_backlog_is_in_the_briefing", [])
def _(t):
    # the human writes the backlog before the first agent starts
    t.d.human("task.create", {"title": "One error shape", "resources": ["src/users/routes.js"]})
    s = Session(t.d.dir.parent / "seed", t.d.url)
    out = s.start("take a task")
    s.end()
    return "One error shape" in out, out[-300:]


if __name__ == "__main__":
    a = argparse.ArgumentParser()
    a.add_argument("--out", required=True)
    root = pathlib.Path(a.parse_args().out).resolve()
    shutil.rmtree(root, ignore_errors=True)
    root.mkdir(parents=True)
    for go in CASES:
        go(root)
    print(json.dumps({"ok": sum(map(bool, RESULTS)), "of": len(RESULTS)}))
