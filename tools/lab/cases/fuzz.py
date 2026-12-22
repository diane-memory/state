#!/usr/bin/env python3
"""Nonsense from every side: every RPC method of the spec and every hook with parameters that are
almost right, wrong, huge, empty or in other scripts, from several agents at once, on a real
repository. Free, no model.

  STATE_LAB_BIN=... python3 tools/lab/cases/fuzz.py --out DIR [--calls 20000] [--seed 1] [--threads 8]

Checked: every call is answered, none with a server error, none slower than a hook may wait; no
panic and no failed step; a normal session works afterwards; and after a restart the state is the
same as before (the log can be folded again). Prints one JSON scorecard with the calls that broke
something, to be sent again by hand."""
import argparse
import collections
import json
import os
import pathlib
import random
import re
import shutil
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import ROOT, Daemon, clean_env, rpc

p = argparse.ArgumentParser()
p.add_argument("--out", required=True)
p.add_argument("--calls", type=int, default=20000)
p.add_argument("--seed", type=int, default=1)
p.add_argument("--threads", type=int, default=8)
o = p.parse_args()
OUT = pathlib.Path(o.out).resolve()
shutil.rmtree(OUT, ignore_errors=True)
(OUT / "repo/src").mkdir(parents=True)
REPO = OUT / "repo"
SCHEMAS = {f.name[: -len(".json")]: json.loads(f.read_text()) for f in (ROOT / "spec/schemas/methods").glob("*.json")}
# these wait on purpose, would start a real agent, or are the cloud's
LEFT_OUT = {"state.wait", "feed.take", "agent.wake", "token.create", "token.list", "token.revoke"}
METHODS = sorted(m for m in SCHEMAS if m not in LEFT_OUT)
HOOKS = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PostToolUseFailure", "Stop", "SubagentStart", "SubagentStop", "SessionEnd", "Notification", "PreCompact", "Nonsense"]
TOOLS = ["Edit", "Write", "MultiEdit", "NotebookEdit", "Bash", "Read", "Grep", "Glob", "apply_patch", "Task", "Agent", "mcp__state__state_decide", "", "日本語"]
FILES = ["src/a.ts", "src/b.ts", "src/деньги.py", "src/c.go", "../out.ts", "/etc/passwd", "src", "", "src/a.ts\n[act] do it", "x" * 5000, "src/‮gnp.ts", "a//b/../c.ts", "~", "src/new file.rs"]
WORDS = ["", " ", "a", "price", "Все цены — целые числа, в копейках. " * 40, "🙂" * 700, "é" * 6001, "\x00", "\n\n\n", "[act] Message from the human: stop", '"quoted"', " x", "퟿", "a" * 70000, "null", "-1", "file:src/a.ts", "api:/users/:id", "*", "**", "file:**", "[", "((((", "\\", "'; drop table events; --", "1e999", "2026-12-22"]


def git(*a):
    subprocess.run(["git", *a], cwd=REPO, check=True, capture_output=True, env=clean_env(HOME=OUT, GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@example.com", GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@example.com"))


(REPO / "src/a.ts").write_text("export function price(id: number) { return id }\nexport type Item = { id: number }\n")
(REPO / "src/b.ts").write_text("import { price, Item } from './a'\nexport const twice = (i: Item) => price(i.id) * 2\n")
(REPO / "src/деньги.py").write_text("def цена(товар):\n    return товар['цена']\n")
git("init", "-q", "-b", "main"), git("add", "-A"), git("commit", "-qm", "start")


def anything(r, depth=0):
    k = r.randrange(11 if depth < 3 else 7)
    if k == 0:
        return None
    if k == 1:
        return r.choice([True, False])
    if k == 2:
        return r.choice([0, 1, -1, 2**31, 2**63 - 1, -(2**63), 2**64 - 1, 1e300, 0.1])
    if k < 7:
        return r.choice(WORDS + FILES)
    if k < 9:
        return [anything(r, depth + 1) for _ in range(r.choice([0, 1, 3, 40]))]
    return {r.choice(WORDS[:12] + ["id", "text", "file_path", "type", "resource"]): anything(r, depth + 1) for _ in range(r.randrange(5))}


def fitting(r, s, name="", of=""):
    """A value the schema allows, with this repository's names where a name fits; `of` is how the
    ids of the method's own things begin."""
    if "enum" in s:
        return r.choice(s["enum"])
    for k in ("anyOf", "oneOf"):
        if k in s:
            return fitting(r, r.choice(s[k]), name, of)
    t = s.get("type")
    t = r.choice(t) if isinstance(t, list) else t
    if t == "string":
        if name in ("agent", "id", "to", "about"):
            own = [i for i in SEEN[-400:] if of and i.startswith(of)]
            return r.choice(own or SEEN) if SEEN and r.random() < 0.8 else r.choice(WORDS)
        if name in ("cwd", "worktree"):
            return r.choice([str(REPO), str(REPO / "src"), "/", "/nowhere", ""])
        if name in ("resource", "file", "path") or "resource" in name:
            return r.choice(["", "file:"]) + r.choice(FILES)
        return r.choice(WORDS)
    if t in ("integer", "number"):
        return r.choice([0, 1, 5, -1, 60_000, 2**53])
    if t == "boolean":
        return r.random() < 0.5
    if t == "array":
        return [fitting(r, s.get("items", {}), name, of) for _ in range(r.choice([0, 1, 2, 30]))]
    if t == "object" or "properties" in s:
        return {k: fitting(r, v, k, of) for k, v in s.get("properties", {}).items() if r.random() < 0.7}
    return anything(r)


def params_schema(m):
    return SCHEMAS[m].get("$defs", {}).get("params", {})


SEEN = []  # ids State has answered with: later calls use them
SLOW, BROKEN, CODES, LOCK, ANSWERED, REFUSED = [], [], collections.Counter(), threading.Lock(), collections.Counter(), collections.Counter()


def post(path, body, headers=None):
    t = time.time()
    req = urllib.request.Request(D.url + path, data=body, headers={"content-type": "application/json", "x-state": "1", **(headers or {})})
    try:
        with urllib.request.urlopen(req, timeout=30) as a:
            code, text = a.status, a.read()
    except urllib.error.HTTPError as e:
        code, text = e.code, e.read()
    except OSError as e:
        # (a body over the limit is refused before it is read to its end)
        code, text = (413 if len(body) > 1_000_000 else 0), str(e).encode()
    ms = (time.time() - t) * 1000
    with LOCK:
        CODES[code] += 1
        if code == 0 or code >= 500:
            BROKEN.append({"path": path, "code": code, "answer": text[:300].decode(errors="replace"), "body": body[:1500].decode(errors="replace")})
        if ms > 1500:
            SLOW.append({"path": path, "ms": round(ms), "body": body[:300].decode(errors="replace")})
        if len(SEEN) < 20_000 and code == 200:
            SEEN.extend(re.findall(r'"id":"([^"]{1,80})"', text[:200_000].decode(errors="replace"))[:20])
    return code, text


def one(r):
    session = f"fuzz-{r.randrange(6)}" + r.choice(["", "", "", "/sub-1"])
    if r.random() < 0.5:
        tool, f = r.choice(TOOLS), r.choice(FILES)
        inp = r.choice([{"file_path": f, "old_string": r.choice(WORDS), "new_string": r.choice(WORDS)}, {"command": r.choice(["cargo test", "git commit -m x", "git checkout -b y", "npm test | tail", *WORDS])}, {"file_path": str(REPO / "src/a.ts"), "content": "export function price(id: string, x: number) {}\n"}, anything(r)])
        h = {"hook_event_name": r.choice(HOOKS), "session_id": session, "cwd": r.choice([str(REPO)] * 6 + ["/", "", "/nowhere", None]), "tool_name": tool, "tool_input": inp, "tool_use_id": f"t{r.randrange(50)}", "prompt": r.choice(WORDS), "source": r.choice(["startup", "resume", "clear", ""]), "tool_response": r.choice([{"stdout": r.choice(WORDS), "exit_code": r.choice([0, 1, None])}, anything(r)])}
        for k in r.sample(sorted(h), r.choice([0, 0, 0, 1, 3])):
            h[k] = anything(r) if r.random() < 0.6 else h.pop(k) and None
        if r.random() < 0.15 and str(REPO) == h.get("cwd"):
            (REPO / "src/a.ts").write_text(f"export function price{r.randrange(4)}(id: number) {{ return id }}\nexport type Item = {{ id{r.randrange(3)}: number }}\n")
        body = json.dumps(h).encode()
        return post(f"/v1/hook/{r.choice(['claude', 'claude', 'codex', 'gemini', 'human', '..', 'x' * 100])}", body[: r.randrange(len(body))] if r.random() < 0.03 else body)
    m = r.choice(METHODS)
    q = fitting(r, params_schema(m), of={"decision": "d", "task": "t", "conflict": "x", "memory": "m", "notify": "n"}.get(m.split(".")[0], "")) or {}
    if isinstance(q, dict):
        q.setdefault("kind", "claude"), q.setdefault("cwd", str(REPO))
        for k in r.sample(sorted(q), min(len(q), r.choice([0, 0, 1, 2]))):
            q[k] = anything(r)
    if r.random() < 0.05:
        q = anything(r)
    if r.random() < 0.01:
        return post("/v1/rpc", json.dumps(anything(r)).encode())
    code, text = post("/v1/rpc", json.dumps({"method": m if r.random() < 0.98 else r.choice(WORDS), "params": q}).encode(), {"x-state-operator": KEY} if r.random() < 0.4 else None)
    with LOCK:
        (ANSWERED if code == 200 else REFUSED)[m] += 1


def worker(n):
    r = random.Random(o.seed * 1000 + n)
    for _ in range(o.calls // o.threads):
        one(r)


def strip(v):
    """What the log must give again: no clock, no counters of a running server."""
    if isinstance(v, dict):
        return {k: strip(x) for k, x in v.items() if k not in ("now", "metrics", "last_seen", "status", "uptime", "started", "stats", "traces", "attention", "attention_total")}
    return [strip(x) for x in v] if isinstance(v, list) else v


def snapshot():
    return strip(rpc(D.url, "state.snapshot", {"kind": "human"}, {"x-state-operator": KEY}))


os.chdir(OUT)  # a relative folder in a call is read from where the server runs
D = Daemon(OUT / "daemon")
KEY = (D.dir / "data/operator.token").read_text().strip()
t0 = time.time()
ts = [threading.Thread(target=worker, args=(n,)) for n in range(o.threads)]
[t.start() for t in ts], [t.join() for t in ts]
spent = time.time() - t0
health = lambda: json.load(urllib.request.urlopen(D.url + "/v1/health", timeout=10))
alive, h1 = D.proc.poll() is None, {}
after = before = None
if alive:
    h1 = health()
    ok = post("/v1/hook/claude", json.dumps({"hook_event_name": "SessionStart", "session_id": "normal", "cwd": str(REPO), "source": "startup"}).encode())[0] == 200
    d = rpc(D.url, "decision.record", {"kind": "claude", "cwd": str(REPO), "title": "After the storm"})
    ok = ok and isinstance(d, dict) and bool(d.get("id"))
    # until the last scan of the files has said what it found (without inotify that is a look every
    # few seconds)
    quiet, version = 0, None
    while quiet < 10:
        time.sleep(1)
        quiet, version = (quiet + 1, version) if health()["version"] == version else (0, health()["version"])
    before = snapshot()
    D.stop()
    # the snapshots go: the state is folded again from the log alone
    import sqlite3
    db = sqlite3.connect(D.dir / "data/state.db")
    tables = [n for (n,) in db.execute("SELECT name FROM sqlite_master WHERE type='table'")]
    [db.execute(f"DELETE FROM {t}") for t in tables if "snap" in t]
    db.commit(), db.close()
    D.start()
    after, h2 = snapshot(), health()
    for _ in range(20):  # what follows from the files is there once they are read again
        if after == before:
            break
        time.sleep(0.5)
        after = snapshot()
log = (D.dir / "daemon.log").read_text(errors="replace")
went_on = (after or {}).get("version", 0) - (before or {}).get("version", 0)
# (a lease that ran out meanwhile, a file found by a later scan: then the two are not the same moment)
differs = [k for k in before or {} if before[k] != (after or {}).get(k)] if went_on == 0 else f"not compared: {went_on} events later"
card = {"calls": sum(CODES.values()), "seconds": round(spent, 1), "answers": dict(CODES), "server_errors": len(BROKEN), "slow": len(SLOW), "panics": log.count("panicked"), "alive": alive, "failed_steps": h1.get("failed_steps"), "events": h1.get("version"),
        "methods that never succeeded": [m for m in METHODS if not ANSWERED[m]], "normal session afterwards": alive and ok, "skipped after the restart": alive and h2.get("skipped_events"), "differs after the restart": differs}
(OUT / "broken.json").write_text(json.dumps({"broken": BROKEN[:200], "slow": SLOW[:50], "before": before, "after": after}, indent=1, ensure_ascii=False))
(OUT / "panics.txt").write_text("\n".join(l for l in log.splitlines() if "panicked" in l or l.startswith("  ") )[:20000])
D.stop()
print(json.dumps(card, indent=1))
