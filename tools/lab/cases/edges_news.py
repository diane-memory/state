"""How late news is between machines over a real line, and what the first briefing on an edge says in
a workspace with two repositories (compared with the same two sessions on one local daemon)."""
import json, time
from edges_stand import *

d = fresh("news")
N = 10
files = dict(FILES)
for i in range(N):
    files[f"src/f{i}.ts"] = f"export function f{i}(a: number): number {{\n  return a;\n}}\n"
    files[f"src/g{i}.ts"] = f'import {{ f{i} }} from "./f{i}";\nexport const g{i} = (x: number): number => f{i}(x);\n'
o = origin(d / "git", files)
blog = origin(d / "git2", {"README.md": "blog\n", "src/post.ts": "export const post = 1;\n"})
out = {}
for name, delay in (("lan", (0, 0)), ("80ms rtt", (.035, .045)), ("250ms rtt", (.11, .14))):
    w = d / name.split()[0]
    c = Cloud(w / "cloud")
    A = Edge(w / "A", c, c.token("laptop"), clone(o, w / "a/shop"), delay)
    B = Edge(w / "B", c, c.token("devbox"), clone(o, w / "b/shop"), delay)
    try:
        a, b = A.session("a"), B.session("b")
        a.start("change the f functions"); b.start("work on the g functions")
        for i in range(N): b.edit(f"src/g{i}.ts", "f%d(x);" % i, "f%d(x) + 0;" % i)
        time.sleep(1.5)
        edge, claim = [], []
        for i in range(N):
            a.write(f"src/f{i}.ts", f"export function f{i}(a: number, unit: string): number {{\n  return a;\n}}\n")
            t0 = time.time()
            got = until(lambda: next((x for x in B.rpc("notify.list", {"kind": "claude", "cwd": B.clone, "process": b.process}) if f"src/f{i}.ts" in json.dumps(x)), None), 10, 0.005)
            edge.append(None if got[0] is None else round(got[0] * 1000))
        for i in range(N):
            t0 = time.time(); a.mcp("state_claim", {"resources": [f"migrations/9{i}.sql"], "reason": "r"}); claim.append((time.time() - t0) * 1000)
        out[name] = {"news on the other edge, ms": edge, "claim ms p50/max": (pct(claim, .5), pct(claim, 1))}
        # an agent asks for something at once after its session starts
        if name.startswith("250"):
            A2 = clone(blog, w / "a/blog", "git@github.com:acme/blog.git")
            A.join(A.tok)  # nothing new for the blog: share it too
            subprocess.run([CTRL, "join", f"{A.upstream}#token={A.tok}"], env=A.e(), cwd=A2)
            A.stop(); A.start()
            c.rpc("decision.record", {"kind": "human", "title": "x"}) if False else None
            e = A.session("e", cwd=A2)
            a.mcp("state_decide", {"title": "Prices are integers in cents", "rationale": "no floats", "resources": ["src/price.ts"]})
            a.mcp("state_task", {"action": "create", "title": "Add VAT to the cart", "resources": ["src/cart.ts"]})
            time.sleep(1)
            out["first briefing on the edge (blog repo)"] = e.hook("SessionStart", source="startup")[1]
            time.sleep(1)
            out["second briefing, same session"] = e.hook("SessionStart", source="resume")[1]
            n = A.session("n", cwd=A2, kind="codex")
            n.start("fresh session that claims at once")
            out["claim at once after start"] = n.mcp("state_claim", {"resources": ["migrations/1.sql"], "reason": "first"})[:300]
    finally:
        for x in (A, B, c): x.stop()
D = Daemon(d / "local")
s, t = clone(o, d / "l/shop"), clone(blog, d / "l/blog", "git@github.com:acme/blog.git")
a = Session(s, D.url); a.start("price work")
a.mcp("state_decide", {"title": "Prices are integers in cents", "rationale": "no floats", "resources": ["src/price.ts"]})
a.mcp("state_task", {"action": "create", "title": "Add VAT to the cart", "resources": ["src/cart.ts"]})
a.mcp("state_claim", {"resources": ["migrations/90.sql"], "reason": "r"})
out["first briefing on a local daemon (blog repo)"] = Session(t, D.url).hook("SessionStart", source="startup")[1]
D.stop()
print(json.dumps(out, indent=1, ensure_ascii=False))
