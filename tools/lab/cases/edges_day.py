"""A laptop closed for a day with unsent work, then opened. All clocks move together (shim); the
laptop's line is dead meanwhile. Also wake-ups asked for while it was away: the edge still running, and
the edge restarted. `claude` on the edges is a stub that only notes that it was started."""
import json, time
from edges_stand import *
d = fresh("day"); o = origin(d / "git")
k = Clock(d, "all")
stub = d / "bin"; stub.mkdir(); (stub / "claude").write_text(f'#!/bin/bash\necho "$(date +%s) $PWD $@" >> {d}/started.txt\necho did it\n'); (stub / "claude").chmod(0o755)
env = {**k.env, "PATH": f"{stub}:{os.environ['PATH']}"}
c = Cloud(d / "cloud", env=k.env)
A = Edge(d / "A", c, c.token("laptop"), clone(o, d / "a/shop"), env=env)
B = Edge(d / "B", c, c.token("devbox"), clone(o, d / "b/shop"), env=env)
out = {}
try:
    a, b, w = A.session("a"), B.session("b"), A.session("w")
    a.start("price takes a unit"); b.start("cart"); w.start("asked to wait"); w.turn_end(); time.sleep(1)
    wid = next(x["id"] for x in c.rpc("agents.list") if x["status"] == "idle")
    A.proxy.set("refuse"); time.sleep(.2)
    a.write("src/price.ts", "export function price(a: number, unit: string): number {\n  return a * 2;\n}\n")
    a.write("src/user.ts", "export function user(id: string): string {\n  return id + 1;\n}\n")
    a.prompt("last thing before the lid closed")
    k.at(10); w2 = c.rpc("agent.wake", {"id": wid, "text": "please rebase", "kind": "human"}); out["wake asked"] = str(w2)[:200]
    k.at(24 * 60); time.sleep(11)
    b2 = B.session("b2"); b2.start("next day: cart rounding"); b2.read("src/price.ts"); b2.edit("src/cart.ts", "a + b, 0", "a + b, 0.0"); time.sleep(.7); b2.sh("true")
    s = c.rpc("state.snapshot")
    out["agents before the laptop is back"] = [(x["name"], x["status"], (x.get("intention") or {}).get("text")) for x in c.rpc("agents.list")]
    n0 = len(c.events())
    A.proxy.set("ok"); time.sleep(8)
    now = time.time() * 1000 + 24 * 3600e3
    ev = c.events()[n0:]
    out["what the log says of yesterday's work: age in minutes"] = [(kk, round((now - t) / 60000, 1), json.dumps(bd)[:110]) for _, t, kk, _, bd in ev if kk in ("touched", "contract_changed", "intention", "notified", "agent_state", "worktree_state")][:14]
    out["agents after"] = [(x["name"], x["status"], round((now - x["last_seen"]) / 60000, 1), (x.get("intention") or {}).get("text")) for x in c.rpc("agents.list")]
    out["told to the agent on the other machine"] = b2.edit("src/cart.ts", "a + b, 0.0", "a + b, 0")
    out["the CLI was started by a day-old wake-up"] = (d / "started.txt").read_text() if (d / "started.txt").exists() else "no"
    # the same request while the edge is not running at all
    A.stop(); (d / "started.txt").unlink(missing_ok=True)
    c.rpc("agent.wake", {"id": wid, "text": "second request", "kind": "human"}); time.sleep(.5)
    A.start(); time.sleep(5)
    out["wake asked while the edge was down, started after it came up"] = (d / "started.txt").exists()
    out["what the log has of that wake"] = [(kk, bd.get("phase")) for _, t, kk, _, bd in c.events() if kk.startswith("wake")]
finally:
    for x in (A, B, c): x.stop()
print(json.dumps(out, indent=1, ensure_ascii=False))
