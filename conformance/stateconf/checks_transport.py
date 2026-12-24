"""Transport and access control: protocol.md §5 and §6, guarantee 1."""
import json

from .core import Admin, Operator, Skip, check, expect, http

OPERATOR_ONLY_LOCAL = ["agent.control", "agent.wake", "lock.freeze", "attention.snooze", "decision.status", "token.create", "token.list", "token.revoke"]
OPERATOR_ONLY_CLOUD = OPERATOR_ONLY_LOCAL + ["hook", "mcp.closed"]


def no_new_events(srv, before, what):
    after = srv.version()
    expect(after == before, f"{what} appended events: version {before} → {after}")


@check("HTTP-1", "HTTP-3")
def envelope_of_a_successful_call(srv):
    """A call with params omitted works and answers {ok: true, result}."""
    r = srv.post_rpc({"method": "log.after"}, srv.reader().headers())
    expect(r.status == 200 and r.json.get("ok") is True and "result" in r.json, f"{r!r}")


@check("HTTP-1", "HTTP-3")
def params_are_an_object(srv):
    """Params of another type are refused, in every method, and break nothing; null is none."""
    for method in ("digest", "state.overview", "state.wait", "task.list", "log.after"):
        for params in ([], [1], "text", 7, True):
            r = srv.post_rpc({"method": method, "params": params}, srv.reader().headers())
            expect(r.status == 400 and r.json and r.json.get("ok") is False and isinstance(r.json.get("error"), str), f"{method} with params {params!r}: {r!r}")
    r = srv.post_rpc({"method": "log.after", "params": None}, srv.reader().headers())
    expect(r.status == 200, f"params null: {r!r}")


@check("HTTP-2", "HTTP-5", profiles=("local",))
def rpc_needs_the_x_state_header(srv):
    before = srv.version()
    r = http("POST", srv.url + "/v1/rpc", {"method": "claim.acquire", "params": {"agent": srv.uniq("a"), "resources": [srv.uniq("db:x")]}})
    expect(r.status == 403 and r.json and r.json.get("ok") is False and isinstance(r.json.get("error"), str), f"without X-State: {r!r}")
    no_new_events(srv, before, "a call without X-State")


@check("HTTP-2", "AUTH-C1", profiles=("cloud",))
def a_cookie_needs_the_x_state_header(srv):
    """A cookie rides along on any browser request: without X-State it is refused."""
    cookie = f"state_{srv.ws.replace('-', '_')}={srv.cfg.token}"
    r = http("POST", srv.url + "/v1/rpc", {"method": "log.after", "params": {}}, {"Cookie": cookie})
    expect(r.status == 403, f"cookie without X-State: {r!r}")
    r = http("POST", srv.url + "/v1/rpc", {"method": "log.after", "params": {}}, {"Cookie": cookie, "X-State": "1"})
    expect(r.ok, f"cookie with X-State: {r!r}")


@check("HTTP-10", "HTTP-4")
def refusals_carry_a_code(srv):
    a = srv.agent()
    for want, method, p, as_ in [
        ("unknown_method", "no.such.method", {}, a),
        ("bad_param", "task.create", {}, a),
        ("bad_param", "claim.acquire", {"resources": [srv.uniq("db:x")], "mode": "sometimes"}, a),
        ("not_found", "task.update", {"id": "tzzzzzzzz", "status": "open"}, a),
        ("not_found", "conflict.resolve", {"id": "xzzzzzzzz"}, a),
    ]:
        r = srv.rpc(method, p, as_, validate=False)
        expect(r.status == 400 and r.json.get("code") == want and r.error, f"{method} {p}: wanted {want}, got {r!r}")
    t = srv.ok("task.create", {"title": srv.uniq("twice")}, a)["id"]
    srv.ok("task.update", {"id": t, "status": "done"}, a)
    r = srv.rpc("task.update", {"id": t, "status": "done"}, a, validate=False)
    expect(r.json.get("code") == "conflict", f"done twice: {r!r}")
    if srv.profile == "local":
        r = http("POST", srv.url + "/v1/rpc", {"method": "log.after", "params": {}})
        expect(r.status == 403 and r.json.get("code") == "forbidden", f"without X-State: {r!r}")
        r = srv.rpc("agent.control", {"id": a.id}, validate=False)
        expect(r.status == 403 and r.json.get("code") == "forbidden", f"an operator method: {r!r}")
    else:
        r = http("POST", srv.url + "/v1/rpc", {"method": "log.after", "params": {}}, {"X-State": "1"})
        expect(r.status == 401 and r.json.get("code") == "unauthenticated", f"without a token: {r!r}")
        r = srv.rpc("agent.control", {"id": a.id}, a, validate=False)
        expect(r.status == 403 and r.json.get("code") == "forbidden", f"an operator method: {r!r}")


@check("HTTP-4", "RPC-1")
def errors_are_400_with_a_sentence(srv):
    r = srv.rpc("no.such.method", {}, srv.reader(), validate=False)
    expect(r.status == 400 and r.json.get("ok") is False and "no.such.method" in (r.error or ""), f"unknown method: {r!r}")
    r = srv.rpc("task.claim", {"agent": srv.uniq("a")}, srv.reader() if srv.profile == "local" else srv.agent(), validate=False)
    expect(r.status == 400 and isinstance(r.error, str) and r.error, f"missing parameter: {r!r}")


@check("HTTP-6", "HTTP-9", "G-REPLAY-2")
def health(srv):
    r = srv.health()
    expect(r.status == 200 and r.json.get("ok") is True, f"{r!r}")
    expect(r.json.get("protocol") == srv.cfg.version, f"the server speaks protocol {r.json.get('protocol')!r}, not {srv.cfg.version}")
    expect(isinstance(r.json.get("skipped_events"), int), f"no skipped_events count: {r!r}")
    expect(isinstance(r.json.get("version"), int), f"no version: {r!r}")
    expect(r.json["version"] >= srv.version() - 50, f"health version {r.json['version']} far behind the log")
    if srv.profile == "local":
        expect(isinstance(r.json.get("workspaces"), int), f"{r!r}")
        for k, t in (("build", str), ("pid", int), ("data", str), ("started_by", str), ("connections", str)):
            expect(isinstance(r.json.get(k, t()), t), f"{k} is optional, and a {t.__name__}: {r!r}")
    else:
        anon = http("GET", srv.url + "/v1/health", timeout=5)
        expect(anon.status == 401, f"a workspace's health without a token: {anon!r}")
        old = http("GET", srv.root + "/healthz", timeout=5)
        expect(old.status == 200 and old.json.get("protocol") == srv.cfg.version, f"/healthz (deprecated): {old!r}")


@check("HTTP-7")
def the_stream_sends_one_event_per_step(srv):
    import threading
    import urllib.request

    url = srv.url + "/v1/stream"
    req = urllib.request.Request(url, headers=srv.reader().headers())
    got = []

    def read():
        try:
            with urllib.request.urlopen(req, timeout=8) as r:
                for line in r:
                    line = line.decode().strip()
                    if line.startswith("data:"):
                        got.append(json.loads(line[5:]))
                        if any("claim_acquired" in g.get("kinds", []) for g in got):
                            return
        except Exception:  # noqa: BLE001 - a timeout ends the read
            pass

    t = threading.Thread(target=read)
    t.start()
    import time

    time.sleep(0.8)
    a = srv.agent()
    a.claim(srv.uniq("db:stream"))
    t.join(10)
    hit = [g for g in got if "claim_acquired" in g.get("kinds", [])]
    expect(hit and isinstance(hit[0].get("v"), int), f"no stream event for the claim: {got}")


@check("HTTP-8", "HTTP-5", profiles=("local",))
def hooks_come_from_hook_clients(srv):
    payload = json.dumps({"hook_event_name": "SessionStart", "session_id": srv.uniq("page"), "cwd": "/x"}).encode()
    before = srv.version()
    for h in [{"Content-Type": "text/plain"}, {"Content-Type": "application/x-www-form-urlencoded"}, {"Content-Type": "application/json", "Sec-Fetch-Site": "cross-site"}]:
        r = http("POST", srv.url + "/v1/hook/claude", payload, h)
        expect(r.status == 403, f"a hook with {h}: {r!r}")
    no_new_events(srv, before, "refused hooks")
    r = http("POST", srv.url + "/v1/hook/claude", payload, {"Content-Type": "application/json"})
    expect(r.status == 200, f"a JSON hook: {r!r}")


# ------------------------------------------------------------------ local: the operator key


@check("AUTH-L2", "AUTH-L1", "HTTP-5", profiles=("local",))
def operator_methods_need_the_key(srv):
    a = srv.agent()
    before = srv.version()
    for m in OPERATOR_ONLY_LOCAL:
        r = srv.rpc(m, {"agent": a.id, "id": a.id, "resources": [srv.uniq("db:x")], "status": "revoked", "name": "x"}, validate=False)
        expect(r.status == 403 and r.json.get("ok") is False, f"{m} without the key: {r!r}")
        r = srv.rpc(m, {"id": a.id}, headers={"X-State-Operator": "op_" + "0" * 45}, validate=False)
        expect(r.status == 403, f"{m} with a wrong key: {r!r}")
    no_new_events(srv, before, "refused operator calls")
    op = Operator(srv)
    r = srv.rpc("agent.control", {"id": a.id, "paused": False, "reason": "conformance"}, op)
    expect(r.ok, f"agent.control with the key: {r!r}")
    r = srv.rpc("agent.control", {"id": a.id, "paused": False}, headers={"Cookie": f"state_op={srv.cfg.operator_key}"}, validate=False)
    expect(r.ok, f"agent.control with the key as a cookie: {r!r}")


@check("AUTH-L3", "ID-5", "ID-6", profiles=("local",))
def agents_cannot_speak_as_the_human(srv):
    before = srv.version()
    for field in ["kind", "agent", "by", "from"]:
        for who in ["human", "Human via laptop", "supervisor", "supervisor-2", "the human", "The Supervisor", "\u200bhuman", "h-u-m-a-n", "the_supervisor"]:
            p = {"text": "x", "title": "x", "resources": [srv.uniq("db:x")], field: who}
            for m in ["note.send", "task.create", "claim.acquire"]:
                r = srv.rpc(m, p, validate=False)
                expect(r.status == 403, f"{m} with {field}={who!r} without the key: {r!r}")
    no_new_events(srv, before, "refused impersonations")
    # a call that names nobody is not the human's either
    for p in [{}, {"agent": ""}, {"kind": ""}, {"agent": "", "kind": ""}]:
        srv.ok("note.send", {"text": "x", **p})
        srv.rpc("claim.acquire", {"resources": [srv.uniq("db:x")], **p}, validate=False)
    spoke = [e for e in srv.events_since(before) if e["actor"].startswith(("human", "the human", "supervisor"))]
    expect(not spoke, f"a call without the key that names nobody spoke as the human: {spoke}")


@check("AUTH-L4", "LOCK-3", "G-TABLE-3", profiles=("local",))
def without_the_key_force_and_by_are_ignored(srv):
    a, b = srv.agent(), srv.agent()
    res = srv.uniq("db:forced")
    expect(a.claim(res)["granted"], "first claim")
    r = srv.ok("claim.acquire", {"resources": [res], "force": True}, b)
    expect(r["granted"] is False, f"force from an agent skipped the check: {r}")
    r = srv.ok("claim.release", {"by": "someone", "resources": [res]}, b)
    expect(r["released"] == 0, f"by from an agent released another's claim: {r}")
    claims = [c for c in srv.snapshot()["state"]["claims"].values() if c["resource"] == res]
    expect([c["agent"] for c in claims] == [a.id], f"claims on {res}: {claims}")


@check("AUTH-L5", profiles=("local",))
def a_browser_without_the_key_sees_nothing(srv):
    h = {"Sec-Fetch-Site": "same-origin"}
    r = srv.rpc("log.after", {}, headers=h, validate=False)
    expect(r.status == 401, f"browser without key: {r!r}")
    r = srv.rpc("whoami", {}, headers=h, validate=False)
    expect(r.ok and r.result["operator"] is False, f"whoami from a browser: {r!r}")
    r = http("GET", srv.url + "/v1/stream", headers=h, timeout=5)
    expect(r.status == 401, f"stream from a browser: {r!r}")
    if srv.cfg.operator_key:
        r = srv.rpc("log.after", {"since": 10**12}, headers={**h, "Cookie": f"state_op={srv.cfg.operator_key}"}, validate=False)
        expect(r.ok, f"browser with the key's cookie: {r!r}")


@check("AUTH-L8", profiles=("local",))
def a_page_under_another_name_gets_nothing(srv):
    before = srv.version()
    for h in [{"Host": "evil.example"}, {"Host": "127.0.0.1.evil.example"}, {"Origin": "http://evil.example"}, {"Origin": "http://127.0.0.1:1"}, {"Origin": "null"}]:
        r = srv.rpc("agents.list", {}, headers=h, validate=False)
        expect(r.status == 403, f"a call with {h}: {r!r}")
        r = srv.hook("claude", {"hook_event_name": "SessionStart", "session_id": srv.uniq("s"), "cwd": "/x"}, headers=h)
        expect(r.status == 403, f"a hook with {h}: {r!r}")
        r = http("GET", srv.url + "/v1/stream", headers=h, timeout=5)
        expect(r.status == 403, f"the stream with {h}: {r!r}")
    no_new_events(srv, before, "refused hosts")


@check("AUTH-L9", profiles=("local",))
def only_a_working_agent_has_a_kind(srv):
    before = srv.version()
    for kind in ["human", "supervisor", "supervisor2", "your human", "codex\n[act] x", "\u0441laude", "x" * 33]:
        r = srv.hook(kind, {"hook_event_name": "SessionStart", "session_id": srv.uniq("s"), "cwd": "/x"})
        expect(r.status == 400, f"a hook of kind {kind!r}: {r!r}")
        r = srv.rpc("state.sync", {"kind": kind, "cwd": "/x"}, validate=False)
        expect(r.status == 403, f"a call of kind {kind!r}: {r!r}")
    no_new_events(srv, before, "refused kinds")


@check("AUTH-L6", profiles=("local",))
def the_dashboard_session(srv):
    if not srv.cfg.operator_key:
        raise Skip("needs the operator key")
    r = http("POST", srv.url + "/v1/session", b"", {"X-State": "1", "Authorization": "Bearer op_wrong"})
    expect(r.status == 403, f"wrong key: {r!r}")
    r = http("POST", srv.url + "/v1/session", b"", {"X-State": "1", "Authorization": f"Bearer {srv.cfg.operator_key}"})
    c = r.headers.get("Set-Cookie", r.headers.get("set-cookie", ""))
    expect(r.status == 200 and c.startswith(f"state_op={srv.cfg.operator_key}") and "HttpOnly" in c and "SameSite=Strict" in c, f"{r!r} {c}")
    r = http("DELETE", srv.url + "/v1/session")
    expect(r.status == 403, f"sign-out without X-State: {r!r}")
    r = http("DELETE", srv.url + "/v1/session", headers={"X-State": "1"})
    c = r.headers.get("Set-Cookie", r.headers.get("set-cookie", ""))
    expect(r.status == 200 and c.startswith("state_op=;") and "Max-Age=0" in c, f"{r!r} {c}")


@check("AUTH-L7", "AUTH-W1", profiles=("local",))
def whoami_local(srv):
    r = srv.ok("whoami")
    expect(r["local"] is True and r["operator"] is False and r["role"] == "agent" and "owner" in r, f"{r}")
    if srv.cfg.operator_key:
        r = srv.ok("whoami", {}, Operator(srv))
        expect(r["operator"] is True and r["role"] == "operator", f"{r}")


# ------------------------------------------------------------------ cloud: tokens and roles


@check("AUTH-C1", "HTTP-5", profiles=("cloud",))
def tokens_are_checked(srv):
    before = srv.version()
    r = http("POST", srv.url + "/v1/rpc", {"method": "log.after", "params": {}}, {"X-State": "1"})
    expect(r.status == 401, f"no token: {r!r}")
    r = http("POST", srv.url + "/v1/rpc", {"method": "log.after", "params": {}}, {"X-State": "1", "Authorization": "Bearer st_" + "0" * 48})
    expect(r.status == 401, f"unknown token: {r!r}")
    r = http("POST", srv.url + "/v1/rpc?token=" + srv.cfg.token, {"method": "log.after", "params": {}}, {"X-State": "1"})
    expect(r.status == 401, f"a token in the query string was accepted: {r!r}")
    if srv.cfg.other_token:
        r = http("POST", srv.url + "/v1/rpc", {"method": "log.after", "params": {}}, {"X-State": "1", "Authorization": f"Bearer {srv.cfg.other_token}"})
        expect(r.status == 403, f"another workspace's token: {r!r}")
    no_new_events(srv, before, "refused credentials")


@check("AUTH-C2", "G-ACCESS-1", "G-ACCESS-2", "HTTP-5", profiles=("cloud",))
def agent_tokens_cannot_use_operator_methods(srv):
    a = srv.agent()
    before = srv.version()
    for m in OPERATOR_ONLY_CLOUD:
        r = srv.rpc(m, {"id": a.id, "resources": [srv.uniq("db:x")], "status": "revoked", "kind": "codex", "payload": {}, "name": "x", "role": "agent"}, a, validate=False)
        expect(r.status == 403 and r.json.get("ok") is False, f"{m} from an agent token: {r!r}")
    no_new_events(srv, before, "refused operator calls")
    r = srv.rpc("agent.control", {"id": a.id, "paused": False, "reason": "conformance"}, Operator(srv))
    expect(r.ok, f"an operator token pausing: {r!r}")


@check("AUTH-C3", "G-ACCESS-4", "ID-6", profiles=("cloud",))
def agent_tokens_cannot_speak_as_the_human(srv):
    a = srv.agent()
    before = srv.version()
    for p in [{"kind": "human"}, {"kind": "The Human"}, {"kind": "supervisor"}, {"agent": "human"}, {"agent": "human via laptop"}, {"agent": "supervisor-1"}, {"agent": "the supervisor"},
              {"agent": "\u200bhuman"}, {"agent": "\u2060supervisor"}, {"agent": "hu.man"}, {"kind": "_human"}]:
        p.update({"text": "x", "resources": [srv.uniq("db:x")]})
        r = srv.rpc("claim.acquire", p, Agent_no_id(a), validate=False)
        expect(r.status == 403, f"agent token with {p}: {r!r}")
    no_new_events(srv, before, "refused impersonations")
    # an empty name is no name: the token speaks as itself, not as whoever works in that folder
    for p in [{"agent": ""}, {"agent": "", "kind": a.kind, "cwd": a.cwd}]:
        got = srv.ok("agent.whoami", p, Raw(srv.token("ci", "agent")[0]))["agent"]
        expect(got.split("-")[1] == "ci", f"an agent token with {p} speaks as {got}")


class Agent_no_id:
    """An agent's token without its agent id filled in."""

    def __init__(self, a):
        self.a = a

    def headers(self):
        return self.a.headers()

    def fill(self, p):
        return p


@check("AUTH-C4", "G-ACCESS-5", "G-ACCESS-3", profiles=("cloud",))
def an_agent_belongs_to_the_first_token_that_used_it(srv):
    a = srv.agent()  # bound to its machine's token by its SessionStart
    other = srv.token("machine", "agent")
    r = srv.rpc("intent.set", {"agent": a.id, "text": "take over"}, Raw(other[0]), validate=False)
    expect(r.status == 403, f"another token spoke for a bound agent: {r!r}")
    r = srv.rpc("intent.set", {"text": "mine"}, a)
    expect(r.ok, f"its own token: {r!r}")
    fresh = srv.uniq("codex")
    r = srv.rpc("intent.set", {"agent": fresh, "text": "first use binds"}, Raw(other[0]))
    expect(r.ok, f"a new agent id: {r!r}")
    r = srv.rpc("intent.set", {"agent": fresh, "text": "second token"}, Raw(srv.token("machine", "agent")[0]), validate=False)
    expect(r.status == 403, f"a second token spoke for an agent the first one bound: {r!r}")
    r = srv.ok("agent.whoami", {"kind": "codex"}, Raw(other[0]))
    expect(r["agent"] == f"codex-{other[1]}", f"default agent of a token: {r}")


@check("AUTH-C10", "G-TABLE-1", "G-ACCESS-3", profiles=("cloud",))
def a_session_family_and_a_machine_belong_to_one_token(srv):
    a = srv.agent()
    other, other_name = srv.token("machine", "agent")
    r = srv.hook(a.kind, {"hook_event_name": "SessionStart", "session_id": a.parent_session + "/x", "cwd": a.cwd}, other)
    expect(r.status == 403, f"another token joined a session family: {r!r}")
    sub = srv.hook(a.kind, {"hook_event_name": "SessionStart", "session_id": a.parent_session + "/own", "cwd": a.cwd}, a.token)
    expect(sub.status == 200, f"the family's own token: {sub!r}")
    r = srv.hook(a.kind, {"hook_event_name": "SessionStart", "session_id": srv.uniq("sess"), "cwd": f"{a.token_name}:/tmp"}, other)
    expect(r.status == 403, f"a token placed an agent on another machine: {r!r}")
    r = srv.hook(a.kind, {"hook_event_name": "SessionStart", "session_id": srv.uniq("sess"), "cwd": f"{other_name}:/tmp"}, other)
    expect(r.status == 200, f"a token on its own machine: {r!r}")


class Raw:
    def __init__(self, token):
        self.token = token

    def headers(self):
        return {"Authorization": f"Bearer {self.token}"}

    def fill(self, p):
        return p


@check("AUTH-C5", "M-NOTE-2", "LOCK-3", "G-TABLE-3", profiles=("cloud",))
def agent_tokens_lose_by_from_force_and_others(srv):
    a, b = srv.agent(), srv.agent()
    res = srv.uniq("db:x")
    expect(a.claim(res)["granted"], "claim")
    r = srv.ok("claim.acquire", {"resources": [res], "force": True}, b)
    expect(r["granted"] is False, f"force from an agent token: {r}")
    r = srv.ok("claim.release", {"resources": [res], "others": True, "reason": "x"}, b)
    expect(r["released"] == 0, f"others from an agent token: {r}")
    before = srv.version()
    srv.ok("note.send", {"to": a.id, "text": "hello", "from": "the human"}, b)
    notes = [e for e in srv.events_since(before) if e["body"]["type"] == "note"]
    expect(notes and all(n["body"]["from"] != "the human" for n in notes), f"an agent token spoke as the human: {notes}")


@check("AUTH-C6", "G-ACCESS-8", profiles=("cloud",))
def an_operator_token_acts_as_the_human(srv):
    op = Operator(srv)
    res = srv.uniq("doc:frozen")
    before = srv.version()
    srv.ok("lock.freeze", {"resources": [res], "reason": "conformance"}, op)
    acq = [e for e in srv.events_since(before) if e["body"]["type"] == "claim_acquired"]
    expect(acq and acq[0]["body"]["claim"]["agent"].startswith("human via "), f"{acq}")
    # another person's name is not theirs to sign with
    a, before = srv.agent(), srv.version()
    for p in [{"from": "human via alice"}, {"by": "human via alice"}, {"agent": "human via alice"}]:
        srv.ok("note.send", {"to": a.id, "text": "x", **p}, op)
    actors = {e["actor"] for e in srv.events_since(before) if e["body"]["type"] == "note"}
    expect(len(actors) == 1 and "alice" not in str(actors) and actors.pop().startswith("human via "), f"an operator signed as another person: {actors}")


@check("AUTH-C7", "G-ACCESS-7", "M-TOKEN-1", profiles=("cloud",))
def only_admins_manage_tokens(srv):
    op = Operator(srv)
    r = srv.rpc("token.create", {"name": srv.uniq("x"), "role": "admin"}, op, validate=False)
    expect(r.status == 403, f"an operator made an admin token: {r!r}")
    r = srv.rpc("token.create", {"name": srv.uniq("x"), "role": "agent"}, op)
    expect(r.ok, f"an operator making an agent token: {r!r}")
    for m in ["token.list", "token.revoke"]:
        r = srv.rpc(m, {"name": "nobody-at-all"}, op, validate=False)
        expect(r.status == 403, f"{m} by an operator: {r!r}")
    t, name = srv.token("revokeme", "agent")
    r = srv.ok("token.list", {}, Admin(srv))
    expect(any(x["name"] == name for x in r["tokens"]) and all(len(x["id"]) <= 16 for x in r["tokens"]), "token.list")
    expect(not any(t in json.dumps(x) for x in r["tokens"]), "token.list shows a secret")
    expect(srv.ok("token.revoke", {"name": name}, Admin(srv))["revoked"] == 1, "revoke")
    r = srv.rpc("log.after", {"since": 10**12}, Raw(t), validate=False)
    expect(r.status == 401, f"a revoked token still works: {r!r}")


@check("AUTH-C8", "AUTH-W1", profiles=("cloud",))
def whoami_cloud(srv):
    r = srv.ok("whoami", {}, Admin(srv))
    expect(r["role"] == "admin" and r["operator"] is True and isinstance(r["name"], str) and "owner" in r, f"{r}")
    t, name = srv.token("who", "agent")
    r = srv.ok("whoami", {}, Raw(t))
    expect(r["role"] == "agent" and r["operator"] is False and r["name"] == name, f"{r}")


@check("AUTH-C9", profiles=("cloud",))
def hooks_and_mcp_refuse_reserved_kinds(srv):
    t, _ = srv.token("machine", "agent")
    for kind in ["human", "supervisor", "x" * 33, "bad.kind"]:
        r = srv.hook(kind, {"hook_event_name": "SessionStart", "session_id": srv.uniq("s"), "cwd": "/x"}, t)
        expect(r.status == 400, f"hook kind {kind!r}: {r!r}")
        r = http("POST", srv.url + "/mcp", {"jsonrpc": "2.0", "id": 1, "method": "ping"}, {"Authorization": f"Bearer {t}", "X-State-Kind": kind})
        expect(r.status == 400, f"MCP kind {kind!r}: {r!r}")


@check("G-ACCESS-6", "G-ACCESS-9", profiles=("cloud",))
def owners_and_unknown_roles(srv):
    """Not reachable over the protocol: tokens with owners come from sign-in, and no token with an unknown role can be made."""
    r = srv.rpc("token.create", {"name": srv.uniq("x"), "role": "bogus"}, Admin(srv), validate=False)
    expect(not r.ok, f"a token with an unknown role was made: {r!r}")
    raise Skip("tokens with owners come from sign-in (out of scope); G-ACCESS-9 checked only as far as no such token can be made")
