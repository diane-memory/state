"""What becomes of notes and decisions that are not about code: small scripted checks through the
real MCP server, no model and no money. One JSON line per check: ok, and what came back.
  STATE_LAB_BIN=... python3 tools/lab/cases/research_notes.py --out DIR"""
import argparse
import json
import pathlib
import subprocess
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import BIN, Daemon, Session

a = argparse.ArgumentParser()
a.add_argument("--out", required=True)
W = pathlib.Path(a.parse_args().out).resolve()
W.mkdir(parents=True)
results = []


def project(name, git=True):
    p = W / name
    p.mkdir()
    (p / "pay.js").write_text("export const a = 1\n")
    if git:
        subprocess.run("git init -qb main && git add -A && git -c user.name=lab -c user.email=lab@example.invalid commit -qm init", shell=True, cwd=p, check=True)
    return p


def check(name, ok, got):
    results.append(ok)
    print(json.dumps({"check": name, "ok": bool(ok), "got": got}, ensure_ascii=False))


def ask(session, tool, **args):
    """The tool's own JSON answer, without the news under it."""
    return json.loads(session.mcp(tool, {**args, "format": "json"}).split("\n")[0])


def team(d, folder, n, **kw):
    out = [Session(folder, d.url, **{"kind": "gemini", "hooks": False, **kw}) for _ in range(n)]
    for s in out:
        s.start("study the process")
        s.mcp("state_sync")
    return out


print(json.dumps({"bin": str(BIN)}))
with Daemon(W / "d1") as d:
    x, y, z = team(d, project("one"), 3)
    ask(x, "state_remember", title="Zinc with light is strong", body="71.2 and 70.4, twenty over the baseline")
    got = [m["body"] for m in ask(y, "state_recall", query="zinc light")["memories"]]
    check("a note keeps its body", got and got[0], got)
    got = z.mcp("state_sync")  # y has read it, so to y it is no news
    check("teammates hear of a note without files", "Zinc" in got, got)
    y.mcp("state_intend", {"text": "study salt", "resources": ["param:salt"]})
    ask(x, "state_remember", title="Salt ruins every zinc run", body="seen twice", anchors=["param:salt"])
    got = y.mcp("state_sync")
    check("who plans to work on an id hears of a note about it", "Salt ruins" in got, got[-200:])
    ask(x, "state_remember", title="Payments retry 3 times", body="The worker retries a failed charge 3 times.")
    got = ask(y, "state_remember", title="Payments retry 5 times", body="The worker retries a failed charge 5 times.")
    check("notes that differ in one digit are two notes", not got["merged"], got)
    first = ask(x, "state_decide", title="Use catalyst X", rationale="r", topic="catalyst", choice="X")["id"]
    got = ask(y, "state_decide", title="Use catalyst Y", rationale="r", topic="catalyst", choice="Y")
    check("decisions that differ in one letter are two decisions", not got.get("duplicate"), got)
    got = ask(x, "state_decide", title="Use catalyst Y", rationale="X failed", topic="catalyst", choice="Y", supersedes=first)
    gone = first not in [q["id"] for q in ask(y, "state_recall", query="catalyst")["decisions"]]
    check("the winner recorded again with supersedes closes the other", gone and got.get("superseded") == first, got)
    got = [m["title"] for m in ask(y, "state_recall", query="pH")["memories"]]
    check("a query that matches nothing finds nothing", not got, got)
    for w in ("alpha", "bravo", "carbon", "delta", "ember", "falcon", "garnet", "helium"):
        ask(x, "state_decide", title=f"Yield plan for {w} runs", rationale=f"{w} series")
    got = [q["title"] for q in ask(y, "state_recall", query="yield plan for helium runs")["decisions"]]
    check("recall ranks decisions", any("helium" in t for t in got), got)
    x.mcp("state_remember", {"title": "Amounts are cents everywhere", "body": "b", "files": ["pay.js"]})
    got = [e[4]["memory"]["anchors"] for e in d.events() if e[2] == "memory_stored" and "cents" in e[4]["memory"]["title"]]
    check("`files` of a note become its anchors", got and got[0], got)
    got = [l.split(" on ")[0] for l in z.mcp("state_overview").split("\n") if l.startswith("- gemini")][:2]
    check("the overview gives teammates different names", len(set(got)) == 2, got)
    for s in (x, y, z):
        s.end()
with Daemon(W / "d2") as d:
    coder, = team(d, project("shop"), 1)
    writer, = team(d, project("papers", git=False), 1)
    ask(writer, "state_decide", title="All chapters are in the past tense", rationale="house style")
    got = coder.mcp("state_sync")
    check("a decision made outside any repository stays out of other projects", "past tense" not in got, got[-150:])
    for s in (coder, writer):
        s.end()
with Daemon(W / "d3") as d:  # agents with hooks, whose steps are not about files
    x, y = team(d, project("lab"), 2, kind="claude", hooks=True)
    x.mcp("state_tell", {"text": "zinc with light gives +20"})
    news = [y.hook("PostToolUse", tool_name="mcp__lab__experiment", tool_input={}, tool_response={"ok": True})[1] for _ in range(20)]
    check("a message to everyone reaches an agent with hooks within 20 steps", any(news), sum(bool(n) for n in news))
    for s in (x, y):
        s.end()
print(json.dumps({"ok": sum(map(bool, results)), "of": len(results)}))
