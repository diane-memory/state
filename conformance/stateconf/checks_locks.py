"""Resources, claims, leases and guarantee 2 (the lock table): protocol.md §4, §11.1, §11.3."""
import random
import time

from .core import Operator, base36, check, expect, now_ms, overlap, parallel, wait_for


def claims_on(srv, resources, waiters=True):
    out = [c for c in srv.snapshot()["state"]["claims"].values() if c["resource"] in resources]
    if not waiters:
        out = [{k: v for k, v in c.items() if k != "waiters"} for c in out]
    return out


def is_operator(a):
    return a == "human" or a.startswith("human ") or a.startswith("supervisor")


def same_family(agents, a, b):
    """[ID-4], from the agents of a snapshot."""
    if a == b:
        return True
    x, y = agents.get(a), agents.get(b)
    if not x or not y:
        return False
    return x["kind"] == y["kind"] and x["session"].split("/")[0] == y["session"].split("/")[0]


def serial(r):
    """[RES-3] for the resources the suite uses: every one but `file:` is serial."""
    return not r.startswith("file:")


def conflicting(agents, live):
    """Pairs of live claims that break G-TABLE-1."""
    out = []
    for i, h in enumerate(live):
        for c in live[i + 1:]:
            if same_family(agents, h["agent"], c["agent"]):
                continue
            if not overlap(h["resource"], c["resource"]):
                continue
            if h["mode"] != "exclusive" and c["mode"] != "exclusive":
                continue
            if is_operator(h["agent"]) or is_operator(c["agent"]) or serial(h["resource"]) or serial(c["resource"]):
                out.append((h, c))
    return out


@check("LOCK-1", "LOCK-2", "M-CLAIM-1", "G-TABLE-1")
def concurrent_claims_on_one_serial_resource(srv):
    """Eight agents claim one serial resource at the same instant: exactly one gets it."""
    agents = [srv.agent() for _ in range(8)]
    res = srv.uniq("db:race")
    results = parallel([lambda a=a: a.claim(res) for a in agents])
    granted = [r for r in results if r["granted"]]
    expect(len(granted) == 1, f"{len(granted)} of 8 were granted {res}")
    held = claims_on(srv, [res])
    expect(len(held) == 1, f"the table holds {len(held)} claims on {res}")


@check("LOCK-1", "RES-2", "M-CLAIM-3")
def overlapping_patterns_block(srv):
    a, b = srv.agent(), srv.agent()
    root = srv.uniq("api:svc")
    expect(a.claim(f"{root}/*")["granted"], "claim on a pattern")
    before = claims_on(srv, [f"{root}/*", f"{root}/users"], waiters=False)
    r = b.claim(f"{root}/users")
    expect(r["granted"] is False, f"a resource under a held pattern was granted: {r}")
    expect(len(r["denied"]) == 1 and r["denied"][0]["claim"] == before[0]["id"], f"denied names the blocking claim: {r}")
    expect(claims_on(srv, [f"{root}/*", f"{root}/users"], waiters=False) == before, "a refused claim changed the table (beyond its waiters)")
    expect(b.claim(f"{root}x/users")["granted"], "a resource beside the pattern was refused")


@check("LOCK-2", "M-CLAIM-1")
def all_or_nothing(srv):
    a, b = srv.agent(), srv.agent()
    held, free = srv.uniq("db:held"), srv.uniq("db:free")
    expect(a.claim(held)["granted"], "first claim")
    before = srv.version()
    r = b.claim([free, held])
    expect(r["granted"] is False, f"{r}")
    acq = [e for e in srv.events_since(before) if e["body"]["type"] == "claim_acquired"]
    expect(not acq, f"a refused call appended claim_acquired: {acq}")
    expect(not claims_on(srv, [free]), "the free resource of a refused call was claimed")


@check("ID-4", "LOCK-1", "LOCK-4")
def a_session_family_shares_its_claims(srv):
    a = srv.agent()
    sub = srv.agent(parent=a, sub=srv.uniq("sub"))
    expect(sub.id != a.id, "a subagent has its own id")
    res = srv.uniq("db:family")
    expect(a.claim(res)["granted"], "claim")
    expect(sub.claim(res)["granted"], "a subagent was kept out by its parent's claim")
    other = srv.agent()
    expect(other.claim(res)["granted"] is False, "another family got in beside a family's claims")
    theirs = srv.agent(parent=other, sub=srv.uniq("sub"))
    theirs.claim(res)
    waits = [w for c in claims_on(srv, [res]) for w in c.get("waiters", {})]
    expect(theirs.id in waits, f"a subagent's wait is not its own: {waits}")
    mine = [c["id"] for c in claims_on(srv, [res]) if c["agent"] == a.id]
    before = srv.version()
    r = a.claim(res)
    expect(r["granted"], "claiming again")
    evs = [e["body"] for e in srv.events_since(before) if e["body"]["type"] in ("claim_released", "claim_acquired")]
    expect([(b["type"], b.get("id"), b.get("reason")) for b in evs[:-1]] == [("claim_released", i, "renewed") for i in mine] and evs[-1]["type"] == "claim_acquired", f"a second claim by the same agent on {res}: {evs}")
    held = claims_on(srv, [res])
    expect([c["agent"] for c in held] == [a.id], f"a family holds one claim, its session's, on {res}: {held}")


@check("LOCK-1", "M-CLAIM-1")
def shared_and_exclusive(srv):
    a, b, c = srv.agent(), srv.agent(), srv.agent()
    res = srv.uniq("queue:jobs")
    expect(a.claim(res, mode="shared")["granted"], "shared")
    expect(b.claim(res, mode="shared")["granted"], "a second shared claim was refused")
    r = c.claim(res)
    expect(r["granted"] is False and len(r["denied"]) == 2, f"exclusive over two shared: {r}")


@check("RES-3", "RES-4", "LOCK-1")
def code_files_inform_and_serial_files_bind(srv):
    a, b = srv.agent(), srv.agent()
    repo = srv.uniq("repo")
    code = f"file:{repo}/src/app.ts"
    r = a.claim(code)
    expect(r["granted"] and r.get("advisory"), f"a code file's claim is not marked advisory: {r}")
    expect(b.claim(code)["granted"], "a claim on a code file kept another agent out")
    for path in ["migrations/0001_init.sql", "package-lock.json", "assets/logo.png", "src/api.generated.ts", "Cargo.lock"]:
        res = f"file:{repo}/{path}"
        expect(a.claim(res)["granted"], f"claim {path}")
        r = b.claim(res)
        expect(r["granted"] is False, f"{path} is serial but was granted twice: {r}")


@check("RES-6", "M-FREEZE-1", "LOCK-1")
def a_folder_is_all_that_is_in_it(srv):
    op = Operator(srv)
    a, b = srv.agent(), srv.agent()
    repo = srv.uniq("repo")
    for i, name in enumerate(["db/migrations/", "db/migrations/**", "db//./migrations/*", "db/migrations"]):
        root = f"file:{repo}{i}/"
        r = a.claim(root + name)
        expect(r["granted"], f"{name}: {r}")
        expect([c["agent"] for c in claims_on(srv, [root + "db/migrations/*"])] == [a.id], f"a claim on {name} does not hold the folder: {r}")
        expect(b.claim(root + "db/migrations/0002_x.sql")["granted"] is False, f"{name} was claimed and a file in it granted")
        expect(srv.ok("claim.release", {"resources": [root + name]}, a)["released"] == 1, f"released by the name {name}")
    r = srv.ok("lock.freeze", {"resources": [f"file:{repo}/web/src/"], "reason": "conformance"}, op)
    expect(b.claim(f"file:{repo}/web/src/main.ts")["granted"] is False, f"a file in a frozen folder was granted: {r}")
    before = srv.version()
    for who, method in [(a, "claim.acquire"), (op, "lock.freeze")]:
        r = srv.rpc(method, {"resources": [f"file:{repo}/web/**/*.ts"], "reason": "conformance"}, who, validate=False)
        expect(r.status == 400 and srv.version() == before, f"{method} on a pattern that holds nothing: {r!r}")


@check("RES-5")
def a_migration_number_is_one_resource(srv):
    a, b = srv.agent(), srv.agent()
    m = f"file:{srv.uniq('repo')}/db/migrations/"
    expect(a.claim(m + "0004")["granted"], "claim a number")
    for name in ["0004_cents.sql", "0004-cents.js", "0004.sql", "0004", "0004*", "0004_init/migration.sql"]:
        expect(b.claim(m + name)["granted"] is False, f"{name} was granted beside 0004")
    for name in ["0005_cents.sql", "00045_x.sql", "2024-01-02_a.sql", "2024-01-02_b.sql"]:
        expect(b.claim(m + name)["granted"], f"{name} was refused beside 0004")
    expect(a.claim(m + "2024-01-02_c.sql")["granted"], "a date alone was taken for a number")
    expect(srv.ok("claim.release", {"resources": [m + "0004_cents.sql"]}, a)["released"] == 1, "the number was not released by the file's name")


@check("M-CLAIM-4", "M-CLAIM-5")
def release(srv):
    a, b = srv.agent(), srv.agent()
    res = srv.uniq("db:rel")
    expect(a.claim(res)["granted"], "claim")
    expect(b.release(resources=[res])["released"] == 0, "an agent released another family's claim")
    expect(a.release(resources=[res])["released"] == 1, "release")
    expect(not claims_on(srv, [res]), "the released claim is still in the table")
    expect(b.claim(res)["granted"], "the released resource could not be claimed")
    expect(b.release()["released"] >= 1, "release everything of the family")


@check("LOCK-5")
def a_refusal_tells_the_holder(srv):
    a, b = srv.agent(), srv.agent()
    res = srv.uniq("db:wait")
    expect(a.claim(res)["granted"], "claim")
    held = claims_on(srv, [res])[0]["id"]
    before = srv.version()
    expect(b.claim(res)["granted"] is False, "second claim")
    blocked = [e["body"] for e in srv.events_since(before) if e["body"]["type"] == "claim_blocked"]
    expect(blocked == [{"type": "claim_blocked", "agent": b.id, "claim": held, "resource": res}], f"{blocked}")
    before = srv.version()
    expect(b.claim(res, retry=True)["granted"] is False, "retry")
    expect(not [e for e in srv.events_since(before) if e["body"]["type"] == "claim_blocked"], "a retry appended claim_blocked")


@check("LOCK-4", "LOCK-5", "LOCK-10")
def a_claim_made_again_keeps_who_waits(srv):
    a, b = srv.agent(), srv.agent()
    res = srv.uniq("db:again")
    expect(a.claim(res, ttl_s=60)["granted"], "claim")
    until = claims_on(srv, [res])[0]["expires"]
    expect(b.claim(res)["granted"] is False, "b waits")
    r = a.claim(res, ttl_s=600)
    expect(r["granted"] and r["expires_in_s"] <= 60, f"claimed again while somebody waits: {r}")
    held = claims_on(srv, [res])
    expect([(list(c["waiters"]), c["expires"]) for c in held] == [([b.id], until)], f"who waits, and until when it is held: {held}")
    before = srv.version()
    srv.ok("claim.release", {"resources": [res]}, a)
    told = [e["body"]["n"] for e in srv.events_since(before) if e["body"]["type"] == "notified"]
    expect([n for n in told if n["agent"] == b.id and n["kind"] == "lock_free"], f"who waited was not told that it is free: {told}")


@check("LOCK-7", "M-CLAIM-2", "ID-1")
def a_claim_is_a_lease(srv):
    a = srv.agent()
    for ttl, want in [(5, 30), (120, 120), (10**7, 86400)]:
        res = srv.uniq("db:lease")
        before = srv.version()
        r = a.claim(res, ttl_s=ttl, reason="conformance")
        expect(r["granted"] and r["lease"] is True and r["expires_in_s"] == want, f"ttl_s {ttl}: {r}")
        acq = [e for e in srv.events_since(before) if e["body"]["type"] == "claim_acquired"]
        expect(len(acq) == 1 and r["claims"] == ["c" + base36(acq[0]["seq"])], f"claim id vs seq: {r['claims']} {[e['seq'] for e in acq]}")
        c = acq[0]["body"]["claim"]
        expect(c["agent"] == a.id and c["mode"] == "exclusive" and c["reason"] == "conformance" and c["resource"] == res, f"{c}")
        expect(c["lease_ms"] == want * 1000 and c["expires"] - c["created"] == want * 1000, f"ttl_s {ttl}: {c}")


@check("LOCK-7", "LOCK-3")
def an_operator_claim_is_not_a_lease(srv):
    op = Operator(srv)
    res = srv.uniq("db:op")
    r = srv.ok("claim.acquire", {"resources": [res]}, op)
    expect(r["granted"], f"{r}")
    c = claims_on(srv, [res])[0]
    expect(c["lease_ms"] == 0 and is_operator(c["agent"]), f"{c}")
    a = srv.agent()
    expect(a.claim(res)["granted"] is False, "an operator's claim on a serial resource did not bind")
    r = srv.ok("claim.acquire", {"resources": [res], "force": True, "by": "human"}, op)
    expect(r["granted"], f"an operator's force: {r}")


@check("M-FREEZE-1", "LOCK-3", "RES-4")
def a_freeze_binds_code(srv):
    op = Operator(srv)
    a, b = srv.agent(), srv.agent()
    code = f"file:{srv.uniq('repo')}/src/app.ts"
    expect(a.claim(code)["granted"], "an agent's advisory claim")
    r = srv.ok("lock.freeze", {"resources": [code], "reason": "conformance"}, op)
    expect(r["granted"], f"a freeze is granted beside older claims: {r}")
    r = b.claim(code)
    expect(r["granted"] is False, f"a frozen code file was granted: {r}")


@check("LOCK-12")
def an_agent_lifts_no_lock_of_the_human(srv):
    op = Operator(srv)
    a, b = srv.agent(), srv.agent()
    mine, frozen = srv.uniq("db:mine"), srv.uniq("db:frozen")
    expect(a.claim(mine)["granted"], "claim")
    srv.ok("lock.freeze", {"resources": [frozen], "reason": "conformance"}, op)
    # (an operator's token that speaks as an agent is what a connected machine sends for one)
    asks = [("agent", b, {})] + ([("machine", op, {"agent": b.id})] if srv.profile == "cloud" else [])
    for who, asker, p in asks:
        for res in [frozen] + ([mine] if srv.profile == "cloud" else []):
            r = srv.rpc("claim.release", {**p, "resources": [res], "others": True, "reason": "conformance"}, asker, validate=False)
            expect(not r.ok or r.result["released"] == 0, f"{who}: released {res}: {r!r}")
            expect(who == "machine" or srv.profile == "cloud" or r.status == 400, f"a refusal that says nothing: {r!r}")
            expect(len(claims_on(srv, [res])) == 1, f"{who}: the lock on {res} is gone")
    if srv.profile == "local":
        r = srv.ok("claim.release", {"resources": [mine], "others": True, "reason": "conformance"}, b)
        expect(r["released"] == 1, f"on one machine an agent gives back another's lock, with a reason: {r}")
    r = srv.ok("claim.release", {"resources": [frozen], "others": True, "reason": "conformance"}, op)
    expect(r["released"] == 1, f"the human did not lift the freeze: {r}")


@check("LOCK-10")
def a_lost_lock_and_a_free_one_are_told(srv):
    op = Operator(srv)
    a, b = srv.agent(), srv.agent()
    res = srv.uniq("db:lost")
    expect(a.claim(res)["granted"], "claim")
    expect(b.claim(res)["granted"] is False, "b waits")
    before = srv.version()
    r = srv.ok("claim.release", {"resources": [res], "by": "human", "reason": "conformance"}, op)
    expect(r["released"] == 1, f"{r}")
    told = [e["body"]["n"] for e in srv.events_since(before) if e["body"]["type"] == "notified"]
    lost = [n for n in told if n["agent"] == a.id and n["kind"] == "lock_lost"]
    free = [n for n in told if n["agent"] == b.id and n["kind"] == "lock_free"]
    expect(lost, f"the holder was not told its lock was taken: {told}")
    expect(free, f"the waiter was not told the lock is free (SHOULD): {told}")


@check("M-CLAIM-6")
def an_operator_that_names_nothing_releases_only_its_own(srv):
    op = Operator(srv)
    a = srv.agent()
    res = srv.uniq("db:kept")
    expect(a.claim(res)["granted"], "claim")
    srv.ok("claim.release", {"by": "human", "reason": "conformance"}, op)
    srv.ok("claim.release", {"reason": "conformance"}, op)
    held = [c["agent"] for c in srv.snapshot()["state"]["claims"].values() if c["resource"] == res]
    expect(held == [a.id], f"a release that names nothing took an agent's claim: {held}")


@check("M-CLAIM-1", "HTTP-4")
def bad_claims_are_refused(srv):
    a = srv.agent()
    before = srv.version()
    for p in [{"resources": []}, {}, {"resources": [srv.uniq("db:x")], "mode": "sometimes"}]:
        r = srv.rpc("claim.acquire", p, a, validate=False)
        expect(r.status == 400, f"{p}: {r!r}")
    r = srv.rpc("claim.release", {"others": True, "ids": ["c1"]}, a, validate=False)
    if srv.profile == "local":
        expect(r.status == 400, f"others without reason: {r!r}")
    acq = [e for e in srv.events_since(before) if e["body"]["type"] in ("claim_acquired", "claim_released")]
    expect(not acq, f"refused calls changed claims: {acq}")


@check("RPC-3")
def lists_as_comma_separated_strings(srv):
    a = srv.agent()
    x, y = srv.uniq("db:l"), srv.uniq("db:l")
    r = srv.ok("claim.acquire", {"resources": f"{x},{y}"}, a)
    expect(r["granted"] and len(r["claims"]) == 2, f"{r}")


@check("G-OVERLAP-1", "RES-1", "RES-2")
def overlap_is_exactly_the_closed_form(srv):
    """Every pair of patterns over a small alphabet: granted exactly when they do not overlap."""
    a, b = srv.agent(), srv.agent()
    root = srv.uniq("db:ov") + "/"
    words = ["", "a", "b", "aa", "ab", "ba"]
    pats = [root + w for w in words] + [root + w + "*" for w in words]
    bad = []
    for p in pats:
        expect(a.claim(p)["granted"], f"claim {p}")
        for q in pats:
            r = b.claim(q, retry=True)
            want = not overlap(p, q)
            if r["granted"] != want:
                bad.append((p[len(root) - 1:], q[len(root) - 1:], r["granted"]))
            if r["granted"]:
                b.release(resources=[q])
        a.release(resources=[p])
    expect(not bad, f"(held, asked, granted) against RES-2: {bad[:10]}")


@check("G-TABLE-1", "LOCK-1", "LOCK-2", "LOCK-4")
def random_concurrent_operations_keep_the_table(srv):
    """Eight sessions (two of them subagents of others) claim and release random patterns at once."""
    root = srv.uniq("db:tbl") + "/"
    words = ["a", "b", "aa", "ab"]
    pats = [root + w for w in words] + [root + w + "*" for w in words] + [root + "*"]
    tops = [srv.agent() for _ in range(6)]
    subs = [srv.agent(parent=tops[0], sub=srv.uniq("s")), srv.agent(parent=tops[1], sub=srv.uniq("s"))]
    everyone = tops + subs
    rng = random.Random(srv.run)
    start = srv.version()

    def worker(a):
        def go():
            for _ in range(25):
                if rng.random() < 0.6:
                    srv.ok("claim.acquire", {"resources": [rng.choice(pats)], "mode": rng.choice(["exclusive", "exclusive", "shared"]), "retry": True}, a)
                else:
                    a.release()
        return go

    parallel([worker(a) for a in everyone])
    snap = srv.snapshot()
    agents = snap["state"]["agents"]
    now = now_ms()
    live = [c for c in snap["state"]["claims"].values() if c["resource"].startswith(root) and c["expires"] > now]
    bad = conflicting(agents, live)
    expect(not bad, f"conflicting live claims in the table: {bad[:3]}")
    # and at every step of the log
    table = {}
    for e in srv.events_since(start):
        b = e["body"]
        if b["type"] == "claim_acquired" and b["claim"]["resource"].startswith(root):
            table[b["claim"]["id"]] = b["claim"]
            bad = conflicting(agents, [c for c in table.values() if c["expires"] > e["ts"]])
            expect(not bad, f"after seq {e['seq']} the table held conflicting claims: {bad[:2]}")
        elif b["type"] == "claim_released":
            table.pop(b["id"], None)


@check("LOCK-8", "G-TABLE-2")
def renewals_only_while_the_lease_lives(srv):
    """Over the whole log: every claim_renewed is for a claim that was still live when it was appended,
    and that no live agent of another family waited for."""
    agents = srv.snapshot()["state"]["agents"]
    claims, over = {}, set()
    bad = []
    for e in srv.events_since(0):
        b = e["body"]
        if b["type"] == "claim_acquired":
            claims[b["claim"]["id"]] = dict(b["claim"])
        elif b["type"] == "claim_released":
            claims.pop(b["id"], None)
        elif b["type"] == "claim_blocked" and b["claim"] in claims:
            claims[b["claim"]]["waiters"] = {**claims[b["claim"]].get("waiters", {}), b["agent"]: e["ts"]}
        elif b["type"] == "agent_state":
            (over.add if b["status"] == "ended" else over.discard)(b["agent"])
        elif b["type"] == "claim_renewed":
            c = claims.get(b["id"])
            if c is None or c["expires"] <= e["ts"] or any(w not in over and w in agents and not same_family(agents, w, c["agent"]) for w in c["waiters"]):
                bad.append(e["seq"])
            elif c:
                c["expires"] = b["expires"]
    expect(not bad, f"claim_renewed for a claim that was not live or that somebody waited for, at seq {bad[:10]}")


@check("LOCK-8", slow=True)
def a_lease_somebody_waits_for_is_not_renewed(srv):
    a, b = srv.agent(), srv.agent()
    mine, wanted = srv.uniq("db:mine"), srv.uniq("db:wanted")
    expect(a.claim([mine, wanted], ttl_s=30)["granted"], "claim")
    expect(b.claim(wanted)["granted"] is False, "b waits")
    before = srv.version()
    time.sleep(17)
    a.hook("UserPromptSubmit", prompt="at work")
    ids = {c["id"]: c["resource"] for c in claims_on(srv, [mine, wanted])}
    renewed = [ids.get(e["body"]["id"]) for e in srv.events_since(before) if e["body"]["type"] == "claim_renewed"]
    expect(wanted not in renewed, f"renewed though somebody waits: {renewed}")


@check("LOCK-9", "G-TABLE-2", "HOOK-5", slow=True)
def an_expired_lease_frees_the_resource(srv):
    a, b = srv.agent(), srv.agent()
    res = srv.uniq("db:exp")
    r = a.claim(res, ttl_s=30)
    expect(r["granted"], "claim")
    cid = r["claims"][0]
    c = claims_on(srv, [res])[0]
    start = srv.version()
    wait = (c["expires"] - now_ms()) / 1000 + 0.5
    time.sleep(max(0, wait))
    a.hook("UserPromptSubmit", prompt="still here")  # a sign of life after the lease ran out
    r = b.claim(res)
    expect(r["granted"], f"an expired claim kept another agent out: {r}")
    rel = wait_for(lambda: [e for e in srv.events_since(start) if e["body"]["type"] == "claim_released" and e["body"]["id"] == cid], 15, 0.5)
    expect(rel and rel[0]["body"]["by"] == "system", f"the expired claim was not released by the system: {rel}")
    ren = [e for e in srv.events_since(start - 5) if e["body"]["type"] == "claim_renewed" and e["body"]["id"] == cid]
    expect(all(x["ts"] < c["expires"] for x in ren), f"an expired lease was renewed: {ren}")


@check("LOCK-11", "HTTP-5")
def only_live_holders_claim(srv):
    a = srv.agent(kind="claude")
    # an id no session registered (in the cloud, named through the agent's own token)
    before = srv.version()
    r = srv.rpc("claim.acquire", {"agent": srv.uniq("nobody"), "resources": [srv.uniq("db:")]}, a, validate=False)
    expect(r.status == 400 and r.json.get("code") == "not_found" and srv.version() == before, f"a claim by an unknown agent: {r!r}")
    # an agent's claims go in the step that ends it
    res = srv.uniq("db:")
    expect(srv.ok("claim.acquire", {"resources": [res]}, a)["granted"], "a live agent's claim")
    before = srv.version()
    a.hook("SessionEnd")
    released = [e for e in srv.events_since(before) if e["body"]["type"] == "claim_released" and e["body"]["resource"] == res]
    expect(released and released[0]["body"]["reason"] == "session ended", f"an ended agent's claim stayed: {released}")
    r = srv.rpc("claim.acquire", {"resources": [srv.uniq("db:")]}, a, validate=False)
    expect(r.status == 400 and r.json.get("code") == "not_found", f"an ended agent claimed: {r!r}")


@check("LOCK-11", "HTTP-5")
def a_first_call_can_be_a_claim(srv):
    """An agent with no hooks (MCP only) whose first call is a claim is registered with it."""
    res = srv.uniq("db:first")
    before = srv.version()
    if srv.profile == "local":
        r = srv.ok("claim.acquire", {"kind": "cursor", "cwd": f"/conformance/{srv.uniq('mcp-only')}", "resources": [res]})
        expect(r["granted"] is True, f"a first contact's claim: {r}")
    else:
        from .checks_remote import mcp

        t, _ = srv.token("mcp-only", "agent")
        call = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "state_claim", "arguments": {"resources": [res]}}}
        r = mcp(srv, t, call, kind="cursor")
        res_ = (r.json or {}).get("result") or {}
        expect(r.status == 200 and not res_.get("isError"), f"a first contact's claim over MCP: {r!r}")
    evs = srv.events_since(before)
    got = [e for e in evs if e["body"]["type"] == "claim_acquired" and e["body"]["claim"]["resource"] == res]
    expect(got, f"no claim for a first contact: {[e['body']['type'] for e in evs]}")
    holder = got[0]["body"]["claim"]["agent"]
    seen = [e for e in evs if e["body"]["type"] == "agent_seen" and e["body"]["agent"] == holder]
    expect(seen and seen[0]["seq"] < got[0]["seq"], f"the claimant {holder} was not registered before its claim")
