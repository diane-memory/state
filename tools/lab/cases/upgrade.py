#!/usr/bin/env python3
"""An upgrade as a user lives it: an old release wired by `state up` in a home of its own, two real
Claude Code sessions at work in one folder, the program replaced under them, `state up` again.

  tools/lab/withkeys python3 tools/lab/cases/upgrade.py --old DIR --new DIR --out DIR [--budget 0.1]

DIR holds the two binaries `state` and `state-hook`. Checked: what was recorded before is there
after; the tools of a session that lived through it still work; the wiring is there once; no event of
the old log is skipped; the next session is told what the last one left. Whose the calls of the
sessions that lived through it are is reported, not checked: an MCP server of 0.3.0 does not say it.
"""
import argparse
import json
import os
import pathlib
import shutil
import sqlite3
import subprocess
import sys
import threading
import time
import urllib.request
import uuid

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import CODE_TOOLS, HAIKU, Ledger, clean_env, free_port, rpc

p = argparse.ArgumentParser()
p.add_argument("--old", required=True)
p.add_argument("--new", required=True)
p.add_argument("--out", required=True)
p.add_argument("--budget", type=float, default=0.1)
o = p.parse_args()
OUT = pathlib.Path(o.out).resolve()
shutil.rmtree(OUT, ignore_errors=True)
for d in ("home", "bin", "tmp", "repo/shop"):
    (OUT / d).mkdir(parents=True)
REPO, PORT, LEDGER = OUT / "repo", free_port(), Ledger()
URL = f"http://127.0.0.1:{PORT}"


def env(**extra):
    path = f"{OUT}/bin:{os.path.dirname(shutil.which('claude'))}:/usr/bin:/bin"
    return clean_env(**{"PATH": path, "HOME": OUT / "home", "TMPDIR": OUT / "tmp", "STATE_ADDR": f"127.0.0.1:{PORT}", "STATE_URL": URL, **extra})


def install(build):
    """As an installer does: a new file under the old name, while the old one may be running."""
    for f in ("state", "state-hook"):
        shutil.copy2(pathlib.Path(build) / f, OUT / "bin" / f"{f}.new")
        os.replace(OUT / "bin" / f"{f}.new", OUT / "bin" / f)


def state(*args):
    r = subprocess.run([OUT / "bin/state", *args], cwd=REPO, env=env(), capture_output=True, text=True, timeout=60)
    return r.stdout + r.stderr


def git(*args):
    subprocess.run(["git", *args], cwd=REPO, check=True, capture_output=True, env=clean_env(HOME=OUT / "home", GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@example.com", GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@example.com"))


class Real(threading.Thread):
    """`claude -p`, wired by nothing but what `state up` wrote into the home."""

    def __init__(self, name, prompt):
        super().__init__(name=name, daemon=True)
        self.prompt, self.session, self.key = prompt, str(uuid.uuid4()), LEDGER.reserve("anthropic", name, o.budget)
        self.text, self.cost = "", None
        self.start()

    def run(self):
        cmd = ["claude", "-p", self.prompt, "--model", HAIKU, "--session-id", self.session, "--allowedTools", CODE_TOOLS + ",mcp__state", "--max-budget-usd", str(o.budget), "--output-format", "json"]
        r = subprocess.run(cmd, cwd=REPO, env=env(ANTHROPIC_API_KEY=os.environ["ANTHROPIC_API_KEY"], DISABLE_AUTOUPDATER="1", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1"), stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=600)
        try:
            d = json.loads(r.stdout)
            self.text, self.cost = d.get("result", ""), d.get("total_cost_usd")
        except ValueError:
            self.text = r.stdout + r.stderr
        LEDGER.settle(self.key, o.budget if self.cost is None else self.cost)


def by_whom(title):
    """The session whose agent recorded the decision with this title."""
    db = sqlite3.connect(f"file:{OUT}/home/.state/state.db?mode=ro", uri=True)
    agents = {}
    for actor, body in db.execute("SELECT actor, body FROM events ORDER BY seq"):
        b = json.loads(body)
        if b["type"] == "agent_seen":
            agents[b["agent"]] = b["session"]
        if b["type"] == "decision_recorded" and b["decision"]["title"] == title:
            return agents.get(actor)
    return None


(REPO / "shop/prices.py").write_text("def price_of(item):\n    return item['cents']\n")
(REPO / "shop/cart.py").write_text("from shop.prices import price_of\n\n\ndef total(items):\n    return sum(price_of(i) for i in items)\n")
git("init", "-q", "-b", "main"), git("add", "-A"), git("commit", "-qm", "start")
checks, texts = {}, {}
try:
    install(o.old)
    texts["up_old"] = state("up", "--no-service")
    first = Real("first", "With State's tools and nothing else: create the task 'Add a currency to prices' with state_task, and record with state_decide the decision 'Prices are integers in cents'. Then rename price_of in shop/prices.py to unit_price; leave shop/cart.py as it is and do not commit. Answer in one sentence: say that shop/cart.py still has to follow.")
    first.join()
    (REPO / "wait.py").write_text(f"import os, time\nwhile not os.path.exists('{OUT}/go'):\n    time.sleep(0.5)\n")
    live = [Real(n, f"Do exactly this, in order. 1) Call state_overview. 2) Run the shell command: python3 wait.py (it takes a minute or two; let it finish). 3) Record with state_decide the decision '{t}'. 4) Call state_overview and answer with the titles of the decisions it lists. Change no files.") for n, t in (("live-1", "Totals are rounded once at the end"), ("live-2", "Discounts apply before tax"))]
    for _ in range(240):
        if subprocess.run(["pgrep", "-f", "python3 wait.py"], capture_output=True, text=True).stdout.count("\n") >= 2:
            break
        time.sleep(0.5)
    time.sleep(2)
    install(o.new)
    texts["status_between"] = state("status")
    texts["up_new"] = state("up", "--no-service")
    (OUT / "go").write_text("")
    [t.join() for t in live]
    view = json.dumps(rpc(URL, "state.overview", {}))
    last = Real("next", "continue")
    last.join()
    texts["status"] = state("status")
    settings = (OUT / "home/.claude/settings.json").read_text()
    health = json.load(urllib.request.urlopen(URL + "/v1/health", timeout=5))
    checks = {
        "status says that the daemon is another build": "NOT THE BUILD" in texts["status_between"],
        "state up says to restart the open agents": "restart the agents that are open now" in texts["up_new"],
        "decisions and task from before are there": all(t in view for t in ("Prices are integers in cents", "Add a currency to prices")),
        "each live session's call after the upgrade was recorded": all(by_whom(t) for t in ("Totals are rounded once at the end", "Discounts apply before tax")),
        "each live session saw the decision from before and its own": [all(w in s.text.lower() for w in ("integers in cents", w2)) for s, w2 in zip(live, ("rounded once", "before tax"))],
        "every hook is wired once": max(settings.count(f'"{e}"') for e in ("SessionStart", "PostToolUse", "Stop")) == 1 and settings.count("state-hook") == len(json.loads(settings)["hooks"]),
        "no event skipped": health.get("skipped_events") == 0 and health.get("failed_steps") == 0,
        "the next session knows what is left": "cart" in last.text.lower(),
    }
finally:
    texts["down"] = state("down")
own = [by_whom(t) == s.session for s, t in zip(live, ("Totals are rounded once at the end", "Discounts apply before tax"))]
card = {"checks": checks, "credited to the live session that called": own, "dollars": round(sum(s.cost or 0 for s in (first, *live, last)), 4), "said": {s.name: s.text[:700] for s in (first, *live, last)}, "texts": texts}
(OUT / "card.json").write_text(json.dumps(card, indent=1))
print(json.dumps(card, indent=1))
