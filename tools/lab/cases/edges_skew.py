"""One machine's clock is off. A lock taken on the right machine: does the skewed one enforce it? A lock
held by an agent on the skewed machine, which works all the time: does it keep it?"""
import json, time
from edges_stand import *
d = fresh("skew"); o = origin(d / "git"); rows = []
for skew in (0, 5, 16, -5, -8):
    w = d / f"s{skew}"; w.mkdir()
    kc, ka, kb = Clock(w, "cloud"), Clock(w, "a"), Clock(w, "b")
    c = Cloud(w / "cloud", env=kc.env)
    A = Edge(w / "A", c, c.token("laptop"), clone(o, w / "a/shop"), env=ka.env)
    kb.at(skew)
    B = Edge(w / "B", c, c.token("devbox"), clone(o, w / "b/shop"), env=kb.env)
    def all_at(m): kc.at(m); ka.at(m); kb.at(m + skew)
    try:
        a, b = A.session("a"), B.session("b"); a.start("a"); b.start("b"); time.sleep(.6)
        a.mcp("state_claim", {"resources": ["migrations/a.sql"], "reason": "long test run"})
        b.mcp("state_claim", {"resources": ["migrations/b.sql"], "reason": "b keeps working"}); time.sleep(.6)
        row = {"skew_min": skew, "B may write A's locked file at minute": [], "B's own lock alive at minute": []}
        for m in range(0, 31):
            all_at(m)
            b.prompt(f"still working {m}")  # a sign of life every minute
            time.sleep(.12)
            if m <= 14:
                if not b.write("migrations/a.sql", "x").startswith("REFUSED"): row["B may write A's locked file at minute"].append(m)
            if m % 5 == 0: time.sleep(5.2)  # a tick of the cloud
            if any("migrations/b.sql" in x["resource"] for x in c.rpc("state.snapshot")["claims"]): row["B's own lock alive at minute"].append(m)
        v = row["B's own lock alive at minute"]; row["B's own lock alive at minute"] = f"{v[0]}..{v[-1]}" if v else "never"
        rows.append(row)
    finally:
        for x in (A, B, c): x.stop()
print(json.dumps(rows, indent=1))
