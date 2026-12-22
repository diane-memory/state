"""The cloud answers "storage did not confirm in time; retry" or "served by another server" to an edge's
push. Does the edge retry? Private Postgres 14 in the run folder: (1) the database hangs for 12 s, (2) a
second server takes the workspace over while the first still answers (a rolling deploy)."""
import json, os, signal, subprocess, sys, time
from edges_stand import *
d = fresh("storage"); o = origin(d / "git"); out = {}
from edges_postgres import Pg
import uuid
pg = Pg(d / "pg"); q = pg.q; SID = str(uuid.uuid4())
dbp = Proxy(pg.port)
db = {"DATABASE_URL": f"postgres://lab@127.0.0.1:{dbp.port}/lab"}
def got(tag): return sorted(json.loads(r)["text"] for r in q("select body from state_events where kind='intention'") if f"{tag}-" in r)
c = Cloud(d / "cloud", env=db)
# this build panics when it stores a binding in Postgres (edges_postgres.py): store it beforehand
c.stop(); q(f"insert into state_bindings values('{c.ws}','family:claude:{SID}','laptop',0)"); c.start()
A = Edge(d / "A", c, c.token("laptop"), clone(o, d / "a/shop"))
c2 = None
try:
    a = A.session("a", session=SID); a.start("start"); time.sleep(1)
    dbp.set("stall"); t0 = time.time(); i = 0
    while time.time() - t0 < 12: a.prompt(f"db-{i:02d}"); i += 1; time.sleep(.5)
    dbp.set("ok"); time.sleep(8); a.prompt(f"db-{i:02d}"); time.sleep(3)
    g = got("db"); out["1 database hung 12 s: prompts sent, in the log, still queued"] = (i + 1, len(g), len(set(g)), A.queued())
    out["1 edge log"] = [l for l in A.log().splitlines() if "refused" in l or "unreach" in l][:4]
    # 2. a second server on the same database takes the workspace over; the balancer still sends the edge to the first
    c2 = object.__new__(Cloud); c2.dir, c2.port, c2.ws, c2.env, c2.admin = d / "cloud2", free_port(), c.ws, db, c.admin; c2.dir.mkdir(); c2.url = f"http://127.0.0.1:{c2.port}/w/{c.ws}"; c2.start(); c2.rpc("agents.list")
    for i in range(20): a.prompt(f"dep-{i:02d}"); time.sleep(.25)
    out["2 lock from the old server"] = a.mcp("state_claim", {"resources": ["migrations/1.sql"], "reason": "a"})[:300]
    A.proxy.target = c2.port; c.stop(); time.sleep(6); a.prompt("dep-20"); time.sleep(4)
    g = got("dep"); out["2 takeover: prompts sent, in the log, still queued"] = (21, len(g), A.queued())
    out["2 missing"] = [f"dep-{i:02d}" for i in range(21) if f"dep-{i:02d}" not in g]
    out["2 edge log"] = [l[:260] for l in A.log().splitlines() if "refused" in l or "unreach" in l][-4:]
finally:
    for x in (A, c, c2):
        if x: x.stop()
    pg.stop()
print(json.dumps(out, indent=1, ensure_ascii=False))
