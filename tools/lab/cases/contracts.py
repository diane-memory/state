"""The contracts case (docs/scale.md): a team of Haiku agents, 32 tasks with undeclared dependencies
on one API, a numbered migration sequence, a decision by the human mid-run, 64 hidden checks on
`main` at the end, which no agent sees. Runs tools/swarm-team.sh, which builds the seed project from
tools/team_contracts.py, under the lab's ledger, then reads the log and the transcripts: every
message State delivered, when, how large, and what the agent touched next.

  STATE_LAB_BIN=... tools/lab/withkeys python3 tools/lab/cases/contracts.py --arm state --out DIR
      [--agents 12] [--each 0.12] [--pool 1.0] [--minutes 30] [--decide-s 60]
  python3 tools/lab/cases/contracts.py --arm state --out DIR --analyze     scores a finished run again

--pool is the most the whole run may cost: that much is reserved, and the agents are stopped when
their running cost comes near it. Prints one JSON scorecard; DIR/deliveries.jsonl has a line per message.
"""
import argparse
import bisect
import collections
import datetime
import glob
import json
import os
import pathlib
import re
import signal
import sqlite3
import statistics
import subprocess
import sys
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import BIN, ROOT, Ledger, clean_env

HAIKU = (0.10e-6, 0.125e-6, 0.01e-6, 0.50e-6)  # dollars per token: input, cache write, cache read, output
MARK = {"high": "act", "warn": "check", "info": "fyi"}


# ---------------------------------------------------------------- the run

def lines(path):
    for l in open(path, errors="replace") if os.path.exists(path) else []:
        try:
            yield json.loads(l)
        except ValueError:
            pass  # a line still being written


def cost(log):
    """(dollars, exact): the result line's cost, or an estimate from the usage so far."""
    seen, chars = {}, 0
    for m in lines(log):
        if m.get("type") == "result":
            return m.get("total_cost_usd") or 0, True
        if m.get("type") == "assistant":
            seen[m["message"]["id"]] = m["message"]["usage"]
            chars += sum(len(json.dumps(c)) for c in m["message"]["content"])
    u = lambda k: sum(x.get(k) or 0 for x in seen.values())
    # streamed usage does not count the output: three characters a token errs on the high side
    return u("input_tokens") * HAIKU[0] + u("cache_creation_input_tokens") * HAIKU[1] + u("cache_read_input_tokens") * HAIKU[2] + chars / 3 * HAIKU[3], False


def stop_agents(root):
    """Ends the `claude` processes that descend from `root` (their runner then writes its report)."""
    kids = collections.defaultdict(list)
    for p in glob.glob("/proc/[0-9]*/stat"):
        try:
            pid, rest = open(p).read().split(" (", 1)
            name, rest = rest.rsplit(") ", 1)
            kids[int(rest.split()[1])].append((int(pid), name))
        except OSError:
            pass
    todo = [root]
    while todo:
        for pid, name in kids[todo.pop()]:
            todo.append(pid)
            if name.startswith("claude"):
                os.kill(pid, signal.SIGTERM)


def run(o, W):
    ledger = Ledger()
    key = ledger.reserve("anthropic", f"contracts-{o.arm}", o.pool)
    env = clean_env(HOME=os.environ["HOME"], ANTHROPIC_API_KEY=os.environ["ANTHROPIC_API_KEY"], DISABLE_AUTOUPDATER="1", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1",
                    STATE_TEAM_CASE="team_contracts", STATE_TEAM_MODE=o.arm, STATE_TEAM_DECIDE_S=o.decide_s, STATE_TEAM_DIR=W, STATE_TEAM_BIN=BIN)
    logs = [W / f"logs/real{i}.jsonl" for i in range(o.agents)]
    spent = lambda: sum(cost(l)[0] for l in logs)
    began, stopped = time.time(), False
    with open(f"{W}.report.txt", "w") as out:  # beside the folder: the runner starts by emptying it
        p = subprocess.Popen(["sh", str(ROOT / "tools/swarm-team.sh"), str(o.agents), str(o.each), str(o.minutes)], env=env, stdout=out, stderr=subprocess.STDOUT)
        while p.poll() is None:
            time.sleep(1)
            if spent() > o.pool * 0.93:
                stopped = True
                stop_agents(p.pid)
    ledger.settle(key, spent())
    (W / "run.json").write_text(json.dumps({"minutes": round((time.time() - began) / 60, 1), "stopped_at_pool": stopped, "bin": str(BIN), "each": o.each, "decide_s": o.decide_s}))


# ---------------------------------------------------------------- what happened

def ms(iso):
    return int(datetime.datetime.fromisoformat(iso.replace("Z", "+00:00")).timestamp() * 1000)


def steps(W, i):
    """One agent's transcript in order: tool calls with their answers, what it said, hook context."""
    out, calls, seen = [], {}, set()
    for f in sorted(glob.glob(f"{W}/claude/projects/*-real-r{i}/*.jsonl")):
        for m in lines(f):
            if m.get("uuid") in seen or not m.get("timestamp"):
                continue
            seen.add(m.get("uuid"))
            t, a = ms(m["timestamp"]), m.get("attachment") or {}
            if a.get("type") == "hook_additional_context":
                c = a.get("content")
                out.append({"t": t, "what": "hook", "event": a.get("hookEvent"), "text": "\n".join(c) if isinstance(c, list) else str(c)})
            content = (m.get("message") or {}).get("content")
            for c in content if isinstance(content, list) else []:
                if c.get("type") == "tool_use":
                    calls[c["id"]] = s = {"t": t, "what": "call", "tool": c["name"].replace("mcp__state__", ""), "input": c["input"], "text": "", "ms": None, "error": False}
                    out.append(s)
                elif c.get("type") == "tool_result" and c.get("tool_use_id") in calls:
                    s, r = calls[c["tool_use_id"]], c.get("content")
                    s.update(text="\n".join(x.get("text", "") for x in r) if isinstance(r, list) else str(r), ms=t - s["t"], error=bool(c.get("is_error")))
                elif c.get("type") == "text" and m["type"] == "assistant":
                    out.append({"t": t, "what": "said", "text": c["text"]})
    return sorted(out, key=lambda s: s["t"])


def deliveries(W, n):
    """Every notification: whom, what, when it was made and delivered, and what followed."""
    db = sqlite3.connect(f"file:{W}/data/state.db?mode=ro", uri=True)
    who, notes = {}, {}
    for seq, ts, kind, body, cause in db.execute("SELECT seq, ts, kind, body, cause FROM events ORDER BY seq"):
        b = json.loads(body)
        if kind == "agent_seen" and "/real/r" in (b.get("cwd") or ""):
            who[b["agent"]] = int(re.search(r"/real/r(\d+)", b["cwd"])[1])
        elif kind == "notified":
            x = b["n"]
            notes[x["id"] or f"N{seq}"] = {"seq": seq, "cause": cause, "agent": who.get(x["agent"]), "severity": MARK.get(x["severity"], x["severity"]), "kind": x["kind"], "made": ts, "delivered": None, "text": x["text"], "refs": x["refs"], "key": x["key"]}
        elif kind == "acked":
            for i in b["ids"]:
                if i in notes and notes[i]["delivered"] is None:
                    notes[i]["delivered"] = ts
    logs = {i: steps(W, i) for i in range(n)}
    for x in notes.values():
        if x["delivered"] is None or x["agent"] is None:
            continue
        log = logs[x["agent"]]
        at = bisect.bisect_left([s["t"] for s in log], x["delivered"] - 3000)
        x["seen"] = next((k for k in range(max(0, at - 40), len(log)) if x["text"][:70] in log[k]["text"]), None)
        files = [r.split("/", 1)[-1] for r in x["refs"] if r.startswith("file:")]
        after = [s for s in log if s["what"] == "call" and s["t"] > x["delivered"]][:8]
        x["next"] = [f"{s['tool']} {json.dumps(s['input'])[:140]}" for s in after]
        x["touched_next"] = any(f in json.dumps(s["input"]) for s in after for f in files)
        x["edited_next"] = any(f in json.dumps(s["input"]) for s in after if s["tool"] in ("Edit", "Write", "MultiEdit") for f in files)
    return list(notes.values()), logs


def scorecard(o, W):
    logs = [f"{W}/logs/real{i}.jsonl" for i in range(o.agents)]
    checks = json.loads((W / "hidden-checks.json").read_text()) if (W / "hidden-checks.json").exists() else {}
    ends = collections.Counter(next((m.get("subtype") for m in lines(l) if m.get("type") == "result"), "stopped") for l in logs)
    card = {"case": "contracts", "arm": o.arm, **json.loads((W / "run.json").read_text()), "agents": o.agents,
            "checks_passed": sum(v is True for v in checks.values()), "checks": len(checks), "failed": {k: v for k, v in checks.items() if v is not True},
            "usd": round(sum(cost(l)[0] for l in logs), 3), "ended": dict(ends)}
    if o.arm == "none":
        return card
    notes, seen = deliveries(W, o.agents)
    with open(W / "deliveries.jsonl", "w") as f:
        for x in notes:
            f.write(json.dumps(x) + "\n")
    # what each model was given fresh, from its streamed usage: a stopped agent has no result line
    usage = {m["message"]["id"]: m["message"]["usage"] for l in logs for m in lines(l) if m.get("type") == "assistant"}
    fresh = sum((u.get("input_tokens") or 0) + (u.get("cache_creation_input_tokens") or 0) for u in usage.values())
    calls = [s for log in seen.values() for s in log if s["what"] == "call" and (s["tool"].startswith("state_"))]
    hook = sum(len(s["text"]) for log in seen.values() for s in log if s["what"] == "hook")
    answers = collections.defaultdict(list)
    for s in calls:
        answers[s["tool"]].append(s)
    table = {}
    for x in notes:
        r = table.setdefault(f"{x['kind']} [{x['severity']}]", collections.defaultdict(list))
        r["made"].append(1)
        if x["delivered"]:
            r["tokens"].append(len(x["text"]) / 4)
            r["wait"].append((x["delivered"] - x["made"]) / 1000)
            r["touched"].append(bool(x.get("touched_next")))
            r["edited"].append(bool(x.get("edited_next")))
    db = sqlite3.connect(f"file:{W}/data/state.db?mode=ro", uri=True)
    status = {}
    for kind, body in db.execute("SELECT kind, body FROM events WHERE kind IN ('task_created', 'task_changed') ORDER BY seq"):
        b = json.loads(body)
        status[b["task"]["id"] if kind == "task_created" else b["id"]] = b["task"]["status"] if kind == "task_created" else b.get("status") or status.get(b["id"])
    card.update({
        "tasks": dict(collections.Counter(status.values())),
        "state_share_of_context": round((hook + sum(len(s["text"]) for s in calls)) / 4 / fresh, 3) if fresh else None,
        "state_tokens": {"hooks": hook // 4, "tools": sum(len(s["text"]) for s in calls) // 4},
        "calls": {k: {"n": len(v), "tokens": sum(len(s["text"]) for s in v) // 4, "errors": sum(s["error"] for s in v), "seconds": round(sum(s["ms"] or 0 for s in v) / 1000)} for k, v in sorted(answers.items())},
        "waited_s": round(sum(s["ms"] or 0 for s in calls if s["input"].get("wait_s")) / 1000),
        "news": {k: {"made": len(r["made"]), "delivered": len(r["tokens"]), "tokens": round(sum(r["tokens"])), "median_wait_s": round(statistics.median(r["wait"]), 1) if r["wait"] else None, "touched_in_8_steps": sum(r["touched"]), "edited_in_8_steps": sum(r["edited"])} for k, r in sorted(table.items())},
    })
    return card


if __name__ == "__main__":
    a = argparse.ArgumentParser()
    a.add_argument("--arm", choices=["state", "none"], default="state")
    a.add_argument("--out", required=True)
    a.add_argument("--agents", type=int, default=12)
    a.add_argument("--each", type=float, default=0.12)
    a.add_argument("--pool", type=float, default=1.0)
    a.add_argument("--minutes", type=int, default=30)
    a.add_argument("--decide-s", type=int, default=60)
    a.add_argument("--analyze", action="store_true")
    o = a.parse_args()
    W = pathlib.Path(o.out).resolve()
    if not o.analyze:
        W.parent.mkdir(parents=True, exist_ok=True)
        run(o, W)
    print(json.dumps(scorecard(o, W)))
