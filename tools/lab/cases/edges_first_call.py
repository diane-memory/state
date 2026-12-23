"""The first State call of an agent that has no hooks (any MCP client) through an edge."""
import json, time
from edges_stand import *

d = fresh("first")
o = origin(d / "git")
out = {}
for name, delay in (("0ms", (0, 0)), ("80ms rtt", (.035, .045)), ("250ms rtt", (.11, .14))):
    w = d / name.split()[0]
    c = Cloud(w / "cloud"); A = Edge(w / "A", c, c.token("laptop"), clone(o, w / "a/shop"), delay)
    try:
        res = {}
        c.rpc("task.create", {"title": "job", "kind": "human"})
        tid = c.rpc("task.list")[0]["id"]
        time.sleep(1)
        calls = [("state_claim", {"resources": ["migrations/%d.sql"], "reason": "mine"}), ("state_task", {"action": "create", "title": "from %d"}), ("state_intend", {"text": "intent %d", "resources": ["src/price.ts"]}), ("state_decide", {"title": "decision %d", "rationale": "why"})]
        n = 0
        for tool, args in calls:
            ok, bad = 0, ""
            for k in range(6):
                n += 1
                s = A.session(f"m{n}", cwd=clone(o, w / f"m/{n}/shop"), kind="gemini", hooks=False)
                r = s.mcp(tool, json.loads(json.dumps(args).replace("%d", str(n))))
                if r.startswith("error"): bad = r[:150]
                else: ok += 1
            res[tool] = (f"{ok}/6 ok", bad)
        time.sleep(1.5)
        ev = c.events()
        res["who the cloud credits"] = {k: sorted({a for _, _, kk, a, _ in ev if kk == k})[:2] for k in ("claim_acquired", "task_created", "intention", "decision_recorded")}
        st = {x["id"]: x for x in c.rpc("agents.list")}
        res["agents with their intent kept"] = sum(1 for x in st.values() if x.get("intention"))
        out[name] = res
    finally:
        for x in (A, c): x.stop()
D = Daemon(d / "local"); s = Session(clone(o, d / "l/shop"), D.url, kind="gemini", hooks=False)
out["local daemon"] = s.mcp("state_claim", {"resources": ["migrations/1.sql"], "reason": "mine"})[:100]; D.stop()
print(json.dumps(out, indent=1, ensure_ascii=False))
