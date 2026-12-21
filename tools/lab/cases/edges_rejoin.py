"""A machine joins again (nothing revoked, nothing queued) while a session is open; the session goes on.
And a session resumed on another machine. Does the team still see their work?"""
import json, time
from edges_stand import *
d = fresh("rejoin"); o = origin(d / "git"); c = Cloud(d / "cloud"); out = {}
A = Edge(d / "A", c, c.token("laptop"), clone(o, d / "a/shop")); B = Edge(d / "B", c, c.token("devbox"), clone(o, d / "b/shop"))
def seen(tag): return sum(1 for *_, k, _, bd in c.events() if k == "touched" and bd["action"] == "write" and tag in bd["resource"])
def step(s, f): s.write(f, "export function price(a: number, x: string): number {\n  return a;\n}\n"); time.sleep(.8)
try:
    a, b = A.session("a"), B.session("b"); a.start("a"); b.start("b"); b.edit("src/cart.ts", "a + b, 0", "a + b, 0.0"); step(a, "src/one.ts")
    out["before: a's write seen"] = seen("one.ts")
    A.stop(); out["join"] = A.join(c.token("laptop")).splitlines()[0]; A.start(); time.sleep(1)
    a.prompt("next turn"); step(a, "src/price.ts"); step(a, "src/two.ts")
    out["after joining again: a's writes seen (of 2)"] = seen("price.ts") + seen("two.ts")
    out["b, who imports price.ts, is told"] = b.sh("true")[:200]; out["a is told"] = a.mcp("state_sync")[:200]
    c.rpc("lock.freeze", {"resources": ["src/user.ts"], "reason": "release day", "kind": "human"}); time.sleep(.6)
    fz = lambda s: s.write("src/user.ts", open(s.path("src/user.ts")).read())[:60]
    out["a writes a file the human froze"] = fz(a)
    n = A.session("n"); n.start("new session"); step(n, "src/three.ts"); out["a new session's write seen"] = seen("three.ts")
    m = B.session("m", session=n.session); m.start("resumed on devbox"); step(m, "src/four.ts"); out["session resumed on the other machine: write seen"] = seen("four.ts")
    ids = {x["id"]: x["cwd"].split(":")[0] for x in c.rpc("agents.list")}; me = c.events()
    from hashlib import sha256
    out["who the cloud says wrote four.ts"] = [bd["agent"] for *_, k, _, bd in me if k == "touched" and "four.ts" in bd["resource"]]
    out["agents by machine"] = ids; out["b is"] = b.mcp("state_overview")[:110]
    out["frozen file: new session, resumed session"] = (fz(n), fz(m))
    out["worktrees in the workspace"] = [x["path"].split(":")[0] for x in c.rpc("state.snapshot")["worktrees"]]
    out["edge log mentions a refusal"] = "refused" in A.log(); out["cloud log"] = [l for l in (c.dir / "cloud.log").read_text().splitlines() if "refused" in l]
finally:
    for x in (A, B, c): x.stop()
print(json.dumps(out, indent=1, ensure_ascii=False))
