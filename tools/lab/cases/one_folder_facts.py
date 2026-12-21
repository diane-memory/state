"""What State says and records when several sessions share ONE checkout: small scripted scenes with
the real hooks and MCP server, no model, no money, about 45 seconds. Companion of one_folder.py.
  STATE_LAB_BIN=... python3 tools/lab/cases/one_folder_facts.py --out DIR
Prints one JSON object: for each fact, whether it holds, and what was seen."""
import argparse
import json
import pathlib
import re
import subprocess
import sys
import threading
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import BIN, Daemon, Session

a = argparse.ArgumentParser()
a.add_argument("--out", required=True)
W = pathlib.Path(a.parse_args().out).resolve()
W.mkdir(parents=True)
facts = {}


def scene(name, task=None):
    """A fresh checkout with its own daemon; sessions ana, ben and cleo in it, each started."""
    repo = W / name / "shop"
    (repo / "src").mkdir(parents=True)
    (repo / "src/format.js").write_text("export function formatMoney(amount) {\n  return `$${amount.toFixed(2)}`;\n}\n")
    (repo / "src/app.js").write_text("import { formatMoney } from './format.js';\nexport function show(x) {\n  return formatMoney(x);\n}\n")
    (repo / "src/list.js").write_text("export const list = [];\n// one\n// two\n// three\n// four\n")
    subprocess.run("git init -qb main && git config user.name dev && git config user.email dev@example.invalid && git add -A && git commit -qm init", shell=True, cwd=repo, check=True)
    d = Daemon(W / name / "daemon")
    if task:
        d.human("task.create", {"cwd": str(repo), **task})
    team = [Session(repo, d.url, log=W / name / f"{n}.jsonl") for n in ("ana", "ben", "cleo")]
    briefs = [s.start("work on the shop") for s in team]
    time.sleep(2)  # State's scanner finds the checkout
    return d, team, briefs


def me(d, s):
    return next(b["agent"] for _, _, k, _, b in d.events() if k == "agent_seen" and b["session"] == s.session)


def news(text):
    """What State added to a step's output."""
    return text.split("[state]", 1)[1] if "[state]" in text else ""


def fact(name, holds, seen):
    facts[name] = {"holds": bool(holds), "seen": str(seen)[:400]}


FAR = r"in their cop(y|ies) of|git pull|on other branches"

# three sessions edit one file: nobody has a copy of their own, there is nothing to pull
d, (ana, ben, cleo), _ = scene("three_editors")
with d:
    ana.edit("src/list.js", "// one", "// one, by ana")
    ben.edit("src/list.js", "// two", "// two, by ben")
    said = cleo.edit("src/list.js", "// three", "// three, by cleo") + cleo.read("src/list.js") + cleo.prompt("go on")
    fact("the third editor is told of one folder, not of other copies", not re.search(FAR, said), news(said))

# a change made by a shell command belongs to the session that ran it
d, (ana, ben, cleo), _ = scene("shell_edit")
with d:
    ben.read("src/app.js")
    ana.read("src/app.js")
    ana.sh("sed -i 's/amount/cents/g' src/format.js")
    time.sleep(1.5)
    by = [b["agent"] for _, _, k, _, b in d.events() if k == "touched" and b["action"] == "write" and b["resource"].endswith("format.js")]
    fact("an edit by sed -i is credited to its session", by == [me(d, ana)], f"credited to {by or 'nobody'}")
    own = ana.read("src/app.js") + ana.prompt("go on")
    fact("a session is not told of its own change", "changed the public API of src/format.js" not in own, news(own))
    said = ben.read("src/app.js") + ben.prompt("go on")
    fact("the others are told who changed it", "someone" not in said, news(said))

# a renamed positional parameter breaks no caller
d, (ana, ben, cleo), _ = scene("renamed_parameter")
with d:
    ben.read("src/app.js")
    ana.edit("src/format.js", "formatMoney(amount) {\n  return `$${amount.", "formatMoney(cents) {\n  return `$${cents.")
    said = ben.read("src/app.js") + ben.prompt("go on")
    fact("a renamed parameter is not an [act]", "[act] claude" not in said, news(said))

# who commits, and what State says about the others' edits that go in
d, (ana, ben, cleo), _ = scene("commit_all")
with d:
    ana.edit("src/app.js", "return formatMoney(x);", "return formatMoney(x || 0);")
    ben.edit("src/list.js", "// two", "// two, half do")
    said = news(ana.sh("git status --short")) + news(ana.sh("git add -A && git commit -qm 'show nothing as zero'"))
    time.sleep(2)
    fact("by the time ana commits everything, she was told that ben's edit is in the tree", "list.js" in said, said or "State said nothing")
    by = [b["commit"]["agent"] for _, _, k, _, b in d.events() if k == "commit"]
    fact("a commit is credited to the session that made it", by == [me(d, ana)], f"made by ana {me(d, ana)}, credited to {by}")

# waiting for a task with nothing left to wait for, while a message comes in
d, (ana, ben, cleo), _ = scene("wait")
with d:
    last = d.human("task.create", {"title": "the last task"})["id"]
    ana.mcp("state_task", {"action": "claim", "id": last})
    got = {}

    def wait():
        t = time.time()
        got["text"] = ana.mcp("state_task", {"action": "list", "wait_s": 20})
        got["s"] = time.time() - t

    w = threading.Thread(target=wait)
    w.start()
    time.sleep(3)
    ben.mcp("state_tell", {"to": me(d, ana), "message": "I committed my part, you can commit yours"})
    w.join()
    fact("a message ends the wait of the session it is for", got["s"] < 10, f"sent after 3 s, shown after {got['s']:.0f} s of wait_s 20; the only task left was the waiter's own")

# a note left on an unfinished task reaches whoever takes the task next
d, (ana, ben, cleo), _ = scene("note")
with d:
    id = d.human("task.create", {"title": "Show cents"})["id"]
    ana.mcp("state_task", {"action": "claim", "id": id})
    ana.mcp("state_task", {"action": "update", "id": id, "status": "claimed", "note": "written and tested, NOT committed"})
    ana.end()
    time.sleep(1)
    said = ben.mcp("state_task", {"action": "list"}) + "\n" + ben.mcp("state_task", {"action": "claim", "id": id})
    fact("the note left on an unfinished task reaches the next agent", "NOT committed" in said, said)

# a backlog written before the first agent starts
d, _, briefs = scene("backlog_first", {"title": "Show cents", "resources": ["src/format.js"]})
with d:
    task = next(b["task"] for _, _, k, _, b in d.events() if k == "task_created")
    fact("a task about this repository is in the briefing", "Show cents" in briefs[0], f"resources {task['resources']}; briefing ends: {briefs[0][-160:]}")

print(json.dumps({"bin": str(BIN), "hold": sum(f["holds"] for f in facts.values()), "of": len(facts), "facts": facts}, ensure_ascii=False, indent=1))
