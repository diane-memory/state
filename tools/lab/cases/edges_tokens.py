"""Token revoked in mid-session, then replaced; one join link used on two machines; one session that
moves to another machine."""
import json, sys, time
from edges_stand import *
d = fresh("tokens"); o = origin(d / "git"); out = {}
c = Cloud(d / "cloud"); ta, tb = c.token("laptop"), c.token("devbox")
A = Edge(d / "A", c, ta, clone(o, d / "a/shop")); B = Edge(d / "B", c, tb, clone(o, d / "b/shop"))
def marks(): return [bd["text"] for *_, k, _, bd in c.events() if k == "intention" and bd["text"].startswith("m-")]
try:
    a, b = A.session("a"), B.session("b"); a.start("m-0 before"); b.start("b"); time.sleep(.7)
    a.mcp("state_claim", {"resources": ["migrations/1.sql"], "reason": "a"})
    # 1. revoke
    out["revoke"] = c.rpc("token.revoke", {"name": "laptop"}); time.sleep(.3)
    out["claim with a revoked token"] = a.mcp("state_claim", {"resources": ["migrations/2.sql"], "reason": "a"})[:300]
    for i in range(5): a.prompt(f"m-{i+1} after the revocation")
    b.mcp("state_claim", {"resources": ["migrations/3.sql"], "reason": "b"})
    b.mcp("state_tell", {"to": "all", "text": "do not touch the cart today"})
    t0 = time.time(); time.sleep(8)
    out["state_sync on the cut-off machine"] = a.mcp("state_sync")[:300]
    out["may write what b locked"] = a.write("migrations/3.sql", "x")[:80]
    out["queued"] = A.queued(); out["edge log"] = A.log()[-420:]
    # 2. a new token: the same name is asked for
    t2 = c.token("laptop"); out["tokens"] = c.cli("tokens", c.ws)
    A.stop(); out["join again"] = A.join(t2).splitlines()[0]; A.start(); time.sleep(3)
    a.prompt("m-9 with the new token"); time.sleep(1.5)
    out["marks in the cloud"] = marks(); out["queued after"] = A.queued()
    out["claims held"] = [(x["resource"], x["agent"][:12]) for x in c.rpc("state.snapshot")["claims"]]
    out["cloud log"] = (c.dir / "cloud.log").read_text()[-600:]
    out["agents"] = [(x["id"], x["cwd"][:12], x["status"], (x.get("intention") or {}).get("text")) for x in c.rpc("agents.list")]
    out["same session claims"] = a.mcp("state_claim", {"resources": ["migrations/4.sql"], "reason": "a"})[:250]
    # 3. a session that moves: the same session id on the other machine (its transcript was copied)
    m = B.session("moved", session=a.session); m.start("m-20 went on on devbox"); m.edit("src/user.ts", "return id", "return  id"); time.sleep(1.5)
    out["moved: marks"] = [x for x in marks() if "m-20" in x]
    out["moved: agents"] = [(x["id"], x["cwd"][:12], x["status"]) for x in c.rpc("agents.list")]
    out["moved: claim"] = m.mcp("state_claim", {"resources": ["migrations/5.sql"], "reason": "m"})[:250]
    out["moved: queued on devbox"] = B.queued()
    out["cloud log 2"] = (c.dir / "cloud.log").read_text()[-300:]
finally:
    for x in (A, B, c): x.stop()
# 4. the same link on two machines
w = d / "twin"; c = Cloud(w / "cloud"); t = c.token("laptop")
A = Edge(w / "A", c, t, clone(o, w / "home/dev/shop")); B = Edge(w / "B", c, t, clone(o, w / "home2/dev/shop"))
try:
    a, b = A.session("a"), B.session("b")
    out["twin join says"] = (w / "A/join.log").read_text().splitlines()[0], (w / "B/join.log").read_text().splitlines()[0]
    a.start("a"); b.start("b"); time.sleep(1)
    out["twin agents"] = [(x["id"], x["cwd"][-30:], x["status"]) for x in c.rpc("agents.list")]
    r = [a.mcp("state_claim", {"resources": ["migrations/1.sql"], "reason": "a"})[:60], b.mcp("state_claim", {"resources": ["migrations/1.sql"], "reason": "b"})[:60]]
    out["twin claims"] = r
    out["twin worktrees"] = [(x["path"][-34:], len(x.get("dirty", []))) for x in c.rpc("state.snapshot")["worktrees"]]
finally:
    for x in (A, B, c): x.stop()
print(json.dumps(out, indent=1, ensure_ascii=False))
