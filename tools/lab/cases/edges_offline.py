"""A minute without the line (connections refused): claims, outbox exactly once, lateness; then lost
acknowledgements; then an edge that restarts while the cloud is away (locks, pause, freeze)."""
import json, signal, sys, time
from collections import Counter
from edges_stand import *

d = fresh("offline"); o = origin(d / "git"); c = Cloud(d / "cloud")
A = Edge(d / "A", c, c.token("laptop"), clone(o, d / "a/shop"), (.035, .045))
B = Edge(d / "B", c, c.token("devbox"), clone(o, d / "b/shop"), (.035, .045))
out = {}
marks = []
def count():
    cnt = Counter()
    for *_, k, _, bd in [(s, t, k, a, b) for s, t, k, a, b in c.events()]:
        if k == "intention" and bd["text"].startswith("mark-"): cnt[bd["text"]] += 1
    return cnt
def prompts(s, tag, n, gap=0):
    for i in range(n):
        m = f"mark-{tag}-{i:03d}"; marks.append(m); s.prompt(m); time.sleep(gap)
try:
    a, b = A.session("a"), B.session("b")
    a.start("a works"); b.start("b works"); time.sleep(1)
    b.mcp("state_claim", {"resources": ["migrations/200.sql"], "reason": "b has it"})
    c.rpc("lock.freeze", {"resources": ["src/price.ts"], "reason": "release day", "kind": "human"})
    time.sleep(1)
    def tries(s=a):
        return {"locked file": s.write("migrations/200.sql", "x")[:90], "frozen file": s.write("src/price.ts", open(s.path("src/price.ts")).read())[:90]}
    out["1 before"] = tries()
    # 1. a minute offline
    A.proxy.set("refuse"); t0 = time.time()
    t = time.time(); out["2 claim offline"] = (a.mcp("state_claim", {"resources": ["migrations/300.sql"], "reason": "a"})[:300], round(time.time() - t, 2))
    prompts(a, "off", 100, .5)
    out["2 offline: "] = tries()
    while time.time() - t0 < 60: time.sleep(.5)
    out["2 queued"] = A.queued()
    t_off = time.time()
    A.proxy.set("ok"); out["2 all delivered after, s"] = round(until(lambda: all(count()[m] for m in marks), 40)[0] or -1, 1)
    # the time the cloud gives to what happened during the minute
    ts = [t / 1000 for s, t, k, _, bd in c.events() if k == "intention" and bd["text"].startswith("mark-off")]
    out["2 time stamps of a minute of work span, s"] = round(max(ts) - min(ts), 1)
    # 2. lost acknowledgements: every third reply is cut
    A.proxy.cut_every = 3; prompts(a, "cut", 120, .05); A.proxy.cut_every = 0
    until(lambda: all(count()[m] for m in marks), 40); time.sleep(1)
    n = count(); out["3 prompts sent, delivered, doubled"] = (len(marks), sum(1 for m in marks if n[m]), sum(1 for m in marks if n[m] > 1))
    # 3. cloud SIGKILLed and SIGTERMed under load
    import threading
    th = threading.Thread(target=prompts, args=(a, "kill", 200, .03)); th.start(); time.sleep(1.5)
    c.stop(signal.SIGKILL); time.sleep(2); c.start(); time.sleep(2); c.stop(); time.sleep(1); c.start(); th.join()
    until(lambda: all(count()[m] for m in marks), 40); time.sleep(2)
    n = count(); out["4 after two cloud restarts"] = (len(marks), sum(1 for m in marks if n[m]), sum(1 for m in marks if n[m] > 1))
    b.mcp("state_claim", {"resources": ["migrations/201.sql"], "reason": "after restart"})
    out["4 lock taken after the restarts known on the other edge, s"] = until(lambda: any("201.sql" in json.dumps(x) for x in A.rpc("state.snapshot")["claims"]), 40)[0]
    c.rpc("agent.control", {"id": next(x["id"] for x in c.rpc("agents.list") if x["cwd"].startswith("laptop:")), "paused": True, "reason": "stop, please", "kind": "human"}); time.sleep(1)
    out["5 paused"] = a.write("src/user.ts", open(a.path("src/user.ts")).read())[:120]
    # 4. the edge restarts while it cannot reach the cloud
    A.proxy.set("refuse"); time.sleep(.3)
    out["6 paused, offline"] = a.write("src/user.ts", open(a.path("src/user.ts")).read())[:120]
    A.stop(); A.start()
    out["6 paused, edge restarted offline"] = a.write("src/user.ts", open(a.path("src/user.ts")).read())[:120]
    out["6 locked and frozen, edge restarted offline"] = tries()
    s2 = A.session("a2"); out["6 briefing offline after restart"] = s2.start("new session")[-420:]
    out["6 edge log"] = A.log()[-700:]
    A.proxy.set("ok"); time.sleep(6)
    out["7 back online"] = a.write("src/user.ts", open(a.path("src/user.ts")).read())[:120]
    out["7 conflicts"] = [x["title"] for x in c.rpc("state.snapshot")["conflicts"] if x.get("kind") == "claim_violation"]
    hk = [json.loads(l) for l in open(A.dir / "a.jsonl")]
    h = [x["ms"] for x in hk if x["what"] == "hook"]; out["hook ms n/p50/p99/max"] = (len(h), pct(h, .5), pct(h, .99), max(h))
finally:
    for x in (A, B, c): x.stop()
print(json.dumps(out, indent=1, ensure_ascii=False))
