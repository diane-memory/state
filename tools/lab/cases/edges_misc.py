"""(1) SQLite server whose file another process holds locked for 9 s: are an edge's facts kept? (2) an
edge started by hand (--upstream) while the server is away; (3) an agent that retries after "not
reachable"; (4) idle cost of an edge; (5) a queue past OUTBOX_MAX."""
import json, os, sqlite3, sys, threading, time
from edges_stand import *
d = fresh("misc"); o = origin(d / "git"); out = {}
def cpu(pid):
    f = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split(); return (int(f[11]) + int(f[12])) / os.sysconf("SC_CLK_TCK")
def rss(pid): return next(int(l.split()[1]) // 1024 for l in open(f"/proc/{pid}/status") if l.startswith("VmRSS"))
c = Cloud(d / "cloud"); A = Edge(d / "A", c, c.token("laptop"), clone(o, d / "a/shop"), (.035, .045)); B = Edge(d / "B", c, c.token("devbox"), clone(o, d / "b/shop"), (.035, .045))
try:
    a, b = A.session("a"), B.session("b"); a.start("start"); b.start("b"); time.sleep(1)
    # 4. idle, sessions open, nothing happening
    p0, b0, t0 = cpu(A.proc.pid), sum(A.proxy.bytes), time.time(); time.sleep(40); dt = time.time() - t0
    out["4 idle edge"] = {"cpu % of a core": round((cpu(A.proc.pid) - p0) / dt * 100, 2), "RSS MB": rss(A.proc.pid), "bytes/min on the line": round((sum(A.proxy.bytes) - b0) / dt * 60)}
    # 1. locked database
    db = sqlite3.connect(c.dir / "data/ws/team/state.db", isolation_level=None); db.execute("BEGIN IMMEDIATE"); t0 = time.time(); n = 0
    while time.time() - t0 < 9: a.prompt(f"lk-{n:02d}"); n += 1; time.sleep(.45)
    db.execute("ROLLBACK"); time.sleep(9)
    got = {bd["text"] for *_, k, _, bd in c.events() if k == "intention"}
    out["1 locked SQLite: sent, in the log, queued"] = (n, sum(f"lk-{i:02d}" in got for i in range(n)), A.queued()); out["1 log"] = [l[:200] for l in A.log().splitlines() if "refused" in l]
    # 3. a slow reply: the agent does what the error tells it, tries again
    A.proxy.set("mute"); r1 = a.mcp("state_task", {"action": "create", "title": "write the migration"}); A.proxy.set("ok"); time.sleep(1)
    r2 = a.mcp("state_task", {"action": "create", "title": "write the migration"}); time.sleep(1)
    out["3 first and second answer"] = (r1[:90], r2[:60]); out["3 tasks with that title"] = sum(t["title"] == "write the migration" for t in c.rpc("task.list"))
    A.proxy.set("mute"); r1 = a.mcp("state_claim", {"resources": ["migrations/7.sql"], "reason": "new column"}); A.proxy.set("ok"); time.sleep(1)
    out["3 claim: a is told"], out["3 claim: b is told"] = r1[:80], b.mcp("state_claim", {"resources": ["migrations/7.sql"], "reason": "b"})[:200]
    # 5. a long time offline
    A.proxy.set("refuse"); cwd = str(A.clone); import http.client
    def post(i, sess):
        h = http.client.HTTPConnection("127.0.0.1", A.port); h.request("POST", "/v1/hook/claude", json.dumps({"hook_event_name": "UserPromptSubmit", "session_id": sess, "cwd": cwd, "prompt": f"long-{i:05d}"}), {"content-type": "application/json"}); h.getresponse().read(); h.close()
    lat = []
    for i in range(20600):
        t = time.time(); post(i, a.session); lat.append((time.time() - t) * 1000)
    out["5 hook ms p50/p99 while the queue fills, and when it is full"] = (pct(lat[:19000], .5), pct(lat[:19000], .99), pct(lat[-500:], .5), pct(lat[-500:], .99))
    out["5 queued"], out["5 edge RSS MB"] = A.queued(), rss(A.proc.pid); A.proxy.set("ok"); t = time.time()
    until(lambda: A.queued() == 0, 90, .3); out["5 drained in s"] = round(time.time() - t, 1); time.sleep(1)
    got = {bd["text"] for *_, k, _, bd in c.events() if k == "intention" and bd["text"].startswith("long-")}
    out["5 sent, arrived, first that arrived"] = (20600, len(got), min(got)); out["5 said anywhere"] = [l[:160] for l in A.log().splitlines() if "drop" in l or "shed" in l][-2:]
    # 2.
    p = Proxy(c.port); p.set("refuse"); E = Edge(d / "E", c, c.token("byhand"), clone(o, d / "e/shop"), joined=False, proxy=p)
    p.set("ok"); time.sleep(12); e = E.session("e"); e.start("by hand"); time.sleep(2)
    out["2 agent known to the workspace after the server came back"] = any(x["cwd"].startswith("byhand:") for x in c.rpc("agents.list")); out["2 log"] = E.log()[:260]; E.stop()
finally:
    for x in (A, B, c): x.stop()
print(json.dumps(out, indent=1, ensure_ascii=False))
