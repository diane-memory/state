"""The line hangs: bytes vanish, nothing closes. Hook latency meanwhile, what a state_* call says and
when, whether the cloud did decide it, how long news and the outbox take to come back afterwards.
Arg: stall (everything hangs for SECS) | old (only connections open at that moment are dead)."""
import json, sys, time
from edges_stand import *

mode, secs = sys.argv[1], float(sys.argv[2]) if len(sys.argv) > 2 else 45
d = fresh("stall-" + mode)
o = origin(d / "git")
c = Cloud(d / "cloud")
A = Edge(d / "A", c, c.token("laptop"), clone(o, d / "a/shop"), (.035, .045))
B = Edge(d / "B", c, c.token("devbox"), clone(o, d / "b/shop"), (.035, .045))
out = {}
def ev_time(marker):
    return next((time.time() for *_, bd in c.events() if marker in json.dumps(bd)), None)
try:
    a, b = A.session("a"), B.session("b")
    a.start("a works"); b.start("b works"); time.sleep(1)
    b.read("src/price.ts"); a.mcp("state_sync"); time.sleep(1)
    t0 = time.time()
    A.proxy.set("stall_old" if mode == "old" else mode)
    lat, calls = [], []
    # B takes a lock A must learn of, and leaves a note for A
    lock = b.mcp("state_claim", {"resources": ["migrations/200.sql"], "reason": "b has it"})[:60]
    a.prompt("marker-during-1")
    t = time.time(); r = a.mcp("state_claim", {"resources": ["migrations/300.sql"], "reason": "a wants it"}); calls.append(("claim", round(time.time() - t, 1), r[:330]))
    t = time.time(); r = a.mcp("state_task", {"action": "create", "title": "created while the line hangs"}); calls.append(("task create", round(time.time() - t, 1), r[:200]))
    arrived = known = None
    n = 0
    end = t0 + (90 if mode == "old" else secs)
    healed = None
    while time.time() < end + 75:
        n += 1
        a.edit("src/user.ts", "return id;", "return id; ") if n % 2 else a.edit("src/user.ts", "return id; ", "return id;")
        if arrived is None and ev_time("marker-during-1"): arrived = time.time()
        if known is None and any("migrations/200.sql" in json.dumps(x) for x in A.rpc("state.snapshot")["claims"]): known = time.time()
        if mode != "old" and healed is None and time.time() > end:
            A.proxy.set("ok"); healed = time.time()
        if arrived and known and (mode == "old" or healed): break
        time.sleep(.4)
    ref = healed or t0
    out["edge's prompt reached the cloud, s after " + ("the line healed" if healed else "the switch")] = arrived and round(arrived - ref, 1)
    out["the other machine's lock reached this edge, s after the same"] = known and round(known - ref, 1)
    hk = [json.loads(l) for l in open(A.dir / "a.jsonl")]
    h = [x["ms"] for x in hk if x["what"] == "hook" and x["t"] > t0]
    out["hook ms while it hung n/p50/p99/max"] = (len(h), pct(h, .5), pct(h, .99), max(h))
    out["calls"] = calls
    time.sleep(3)
    s = c.rpc("state.snapshot")
    out["cloud afterwards: claims"] = [(x["resource"], x["agent"]) for x in s["claims"]]
    out["cloud afterwards: tasks"] = [x["title"] for x in s["tasks"]]
    out["edge log"] = A.log()[-900:]
finally:
    for x in (A, B, c): x.stop()
print(json.dumps(out, indent=1, ensure_ascii=False))
