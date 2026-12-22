"""A release is rolled out one machine at a time: a server and two machines of two versions, in both
orders. After each step the same day's work, between sessions that lived through it and new ones:
does everybody still see the locks, tasks, news, decisions and pauses of the others, and is nothing lost?
  OLD=DIR NEW=DIR python3 tools/lab/cases/edges_versions.py       (each with `state` and `state-hook`)"""
import json, os, time
from edges_stand import *

OLD, NEW = os.environ["OLD"], os.environ["NEW"]
DAYS = ["price", "stock", "coupon", "parcel"]  # each day its own file, used by one of the other machine
FILES = {"package.json": '{"name":"shop","version":"1.0.0"}\n', "migrations/001.sql": "create table a(id int);\n"}
for f in DAYS:
    FILES[f"src/{f}.ts"] = f"export function {f}(a: number): number {{\n  return a * 2;\n}}\n"
    FILES[f"src/{f}-page.ts"] = f'import {{ {f} }} from "./{f}";\nexport const page = () => {f}(1);\n'
d = fresh("versions"); o = origin(d / "git", FILES)


def day(n, c, A, B, lived):
    """What works, by name. `lived`: the sessions that were there from the start."""
    ok, (la, lb), f = {}, lived, DAYS[n]
    a, b = A.session(f"a{n}"), B.session(f"b{n}")
    a.start(f"rework the {f}"); b.start(f"the page of the {f}")
    b.read(f"src/{f}-page.ts"); time.sleep(.8)
    lock = f"migrations/{100 + n}.sql"
    a.mcp("state_claim", {"resources": [lock], "reason": "next migration"})
    ok["a lock binds on the other machine"] = until(lambda: b.write(lock, "x").startswith("REFUSED"), 5, .3)[1]
    ok["also for the session that lived through it"] = lb.write(lock, "x").startswith("REFUSED")
    b.mcp("state_task", {"action": "create", "title": f"job {n}"})
    task = until(lambda: next((t["id"] for t in c.rpc("task.list", {}) if t["title"] == f"job {n}"), None), 5, .2)[1]
    ok["a task is taken once"] = bool(task) and ['"claimed":true' in s.mcp("state_task", {"action": "claim", "id": task, "format": "json"}).replace(" ", "") for s in (la, b)] == [True, False]
    a.write(f"src/{f}.ts", f"export function {f}(a: number, currency: string): number {{\n  return a * 2;\n}}\n")
    ok["a changed API is told"] = until(lambda: "currency: string" in b.read(f"src/{f}-page.ts"), 8, .4)[1]
    a.mcp("state_decide", {"title": f"The {f} module takes a currency", "rationale": "other countries"}); time.sleep(1)
    ok["a decision is in the next briefing"] = f"The {f} module takes a currency" in B.session(f"n{n}").start("look")
    who = next(x["id"] for x in c.rpc("agents.list") if x["session"] == b.id) if hasattr(b, "id") else B.rpc("agent.whoami", {"kind": b.kind, "cwd": b.cwd, "process": b.process})["agent"]
    c.rpc("agent.control", {"id": who, "paused": True, "reason": "wait"})
    ok["a pause stops it"] = until(lambda: b.write("src/x.ts", "x").startswith("REFUSED"), 5, .3)[1]
    c.rpc("agent.control", {"id": who, "paused": False})
    ok["and ends"] = until(lambda: not b.write("src/x.ts", "x").startswith("REFUSED"), 5, .3)[1]
    for s in (a, b): s.end()
    ok["nothing waits to be sent"] = until(lambda: A.queued() + B.queued() == 0, 10, .3)[1]
    seq = lambda e: rpc(e.url, "state.snapshot", {}, {"x-state-cwd": e.clone})["version"]
    ok["both replicas follow"] = until(lambda: seq(A) == seq(B) == c.rpc("state.snapshot")["version"], 10, .3)[1]
    health = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{c.port}/healthz").read())
    ok["the server read every event"] = health.get("skipped_events") == 0
    ok["no step was refused"] = "refused" not in A.log() + B.log()
    return ok


out = {}
for order in ("server first", "machines first"):
    w = d / order.split()[0]; w.mkdir()
    c = Cloud(w / "cloud", bin=OLD)
    A = Edge(w / "A", c, c.token("laptop"), clone(o, w / "a/shop"), bin=OLD)
    B = Edge(w / "B", c, c.token("devbox"), clone(o, w / "b/shop"), bin=OLD)
    try:
        lived = A.session("live-a"), B.session("live-b")
        lived[0].start("since yesterday"); lived[1].start("since yesterday too"); time.sleep(.5)
        steps = [("all old", None)] + ([("new server", c), ("and one machine", A), ("all new", B)] if order == "server first" else [("one new machine", A), ("both machines", B), ("all new", c)])
        for n, (name, part) in enumerate(steps):
            if part:
                part.stop(); part.bin = pathlib.Path(NEW); part.start(); time.sleep(1.5)
            r = day(n, c, A, B, lived)
            out[f"{order}: {name}"] = "all right" if all(r.values()) else [k for k, v in r.items() if not v]
    finally:
        for x in (A, B, c): x.stop()
print(json.dumps(out, indent=1))
print("runs in", d)
