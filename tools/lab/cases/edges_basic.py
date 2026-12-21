"""Two machines, 40-125 ms each way: are clones recognized, how late is news, one winner per lock/task,
hook latency, first briefing."""
import json, time, threading
from edges_stand import *

d = fresh("basic")
o = origin(d / "git")
c = Cloud(d / "cloud")
A = Edge(d / "A", c, c.token("laptop"), clone(o, d / "a/shop"), (0.04, 0.125))
B = Edge(d / "B", c, c.token("devbox"), clone(o, d / "b/work/shop-copy", "https://github.com/acme/shop"), (0.04, 0.125))
out = {}
try:
    a, b = A.session("a"), B.session("b")
    out["brief_a"] = a.start("change price to take a currency")
    out["brief_b_at_once"] = b.start("work on the cart total")
    b.read("src/cart.ts"); b.read("src/price.ts")
    b.edit("src/cart.ts", "a + b, 0", "a + b, 0.0")
    time.sleep(2)
    out["agents"] = [(x["id"], x["repo"], x["cwd"], x["worktree"]) for x in c.rpc("agents.list")]
    # news: A breaks price's API; how long until B's hook carries it
    late = []
    for i in range(6):
        cur = open(a.path("src/price.ts")).read()
        t0 = time.time()
        a.write("src/price.ts", f"export function price(a: number, cur{i}: string): number {{\n  return a * 2;\n}}\n")
        seen = until(lambda: any(k == "contract_changed" and f"cur{i}" in json.dumps(bd) for _, _, k, _, bd in c.events()), 10, 0.01)[0]
        got = until(lambda: next((x for x in B.rpc("notify.list", {"kind": "claude", "cwd": B.clone, "process": b.process}) if "price" in json.dumps(x)), None), 10, 0.01)
        late.append((seen, got[0]))
        if i == 0:
            out["news_text"] = b.sh("true")
        else:
            b.sh("true")
        time.sleep(1.2)
    out["news_seconds(cloud,edgeB)"] = late
    # locks and tasks: 12 races
    wins = []
    for i in range(12):
        res = {}
        tid = c.rpc("task.create", {"title": f"job {i}", "kind": "human"})["id"]
        def go(who, s):
            r = s.mcp("state_claim", {"resources": [f"migrations/{100+i}.sql"], "reason": "race", "format": "json"})
            t = s.mcp("state_task", {"action": "claim", "id": tid, "format": "json"})
            res[who] = ('"granted":true' in r.replace(" ", ""), '"claimed":true' in t.replace(" ", ""), r[:160], t[:160])
        ts = [threading.Thread(target=go, args=x) for x in (("a", a), ("b", b))]
        [t.start() for t in ts]; [t.join() for t in ts]
        wins.append((res["a"][0] + res["b"][0], res["a"][1] + res["b"][1]))
        if i == 0: out["race_example"] = res
    out["wins(lock,task)"] = wins
    ms = [json.loads(l) for l in open(A.dir / "a.jsonl")] + [json.loads(l) for l in open(B.dir / "b.jsonl")]
    h = [m["ms"] for m in ms if m["what"] == "hook"]
    m = [x["ms"] for x in ms if x["what"] == "mcp"]
    out["hook_ms p50/p99/max"] = (pct(h, .5), pct(h, .99), max(h)); out["mcp_ms p50/max"] = (pct(m, .5), max(m))
finally:
    for x in (A, B, c): x.stop()
print(json.dumps(out, indent=1, ensure_ascii=False))
