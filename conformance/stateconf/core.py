"""The runner's core: the HTTP client, agents and operators, checks and their registry.

Everything goes over HTTP. Nothing here knows how a server is built: what a check needs from
the outside (a restart command, a file system the server can see) is a runner option.
"""
import json
import os
import random
import string
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

# ------------------------------------------------------------------ results


class Skip(Exception):
    """The check cannot run here (profile, missing option); not a failure."""


class Fail(AssertionError):
    pass


def expect(cond, msg):
    if not cond:
        raise Fail(msg)


CHECKS = []


def check(*reqs, profiles=("local", "cloud"), needs=(), slow=False):
    """Register a check of the requirements `reqs` (ids in spec/)."""

    def wrap(f):
        CHECKS.append({"fn": f, "name": f.__name__, "reqs": list(reqs), "profiles": profiles, "needs": needs, "slow": slow, "doc": (f.__doc__ or "").strip()})
        return f

    return wrap


# ------------------------------------------------------------------ HTTP


class Response:
    def __init__(self, status, body, headers):
        self.status = status
        self.raw = body
        self.headers = headers
        try:
            self.json = json.loads(body) if body else None
        except ValueError:
            self.json = None

    @property
    def ok(self):
        return self.status == 200 and isinstance(self.json, dict) and self.json.get("ok") is True

    @property
    def result(self):
        return self.json.get("result") if isinstance(self.json, dict) else None

    @property
    def error(self):
        return self.json.get("error") if isinstance(self.json, dict) else None

    def __repr__(self):
        return f"<{self.status} {self.raw[:300]!r}>"


def http(method, url, body=None, headers=None, timeout=70):
    data = None
    h = dict(headers or {})
    if body is not None:
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        h.setdefault("Content-Type", "application/json")
    req = urllib.request.Request(url, data=data, method=method, headers=h)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return Response(r.status, r.read().decode("utf-8", "replace"), dict(r.headers))
    except urllib.error.HTTPError as e:
        return Response(e.code, e.read().decode("utf-8", "replace"), dict(e.headers))


# ------------------------------------------------------------------ identity helpers


def fnv1a64(data: bytes) -> int:
    h = 0xCBF29CE484222325
    for b in data:
        h ^= b
        h = (h * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return h


def hook_agent_id(kind, session):
    """[ID-2]: the id of an agent known through hooks."""
    k = "".join(c for c in kind if c.isascii() and (c.isalnum() or c == "_"))[:20]
    return f"{k}-{fnv1a64(session.encode()):016x}"[: len(k) + 11]


def base36(n):
    d = "0123456789abcdefghijklmnopqrstuvwxyz"
    s = ""
    while True:
        s = d[n % 36] + s
        n //= 36
        if n == 0:
            return s


def covers(p, r):
    """[RES-1]"""
    return r.startswith(p[:-1]) if p.endswith("*") else p == r


def overlap(a, b):
    """[RES-2], closed form."""
    pa, pb = a.endswith("*"), b.endswith("*")
    if not pa and not pb:
        return a == b
    if pa and not pb:
        return b.startswith(a[:-1])
    if pb and not pa:
        return a.startswith(b[:-1])
    return a[:-1].startswith(b[:-1]) or b[:-1].startswith(a[:-1])


SERIAL_HINT = "Serial resources: any scheme but file:, migrations, lockfiles, generated, binary"


# ------------------------------------------------------------------ the server under test


class Server:
    def __init__(self, cfg):
        self.cfg = cfg
        self.url = cfg.url.rstrip("/")
        self.profile = cfg.profile
        self.run = "".join(random.choice(string.ascii_lowercase + string.digits) for _ in range(6))
        self.lock = threading.Lock()
        self.tokens = {}  # name -> token (cloud)
        self.n = 0
        self.schemas = None
        self.schema_errors = []  # (method, where, errors)

    # names unique to this run, so checks never meet another run's data
    def uniq(self, stem):
        with self.lock:
            self.n += 1
            return f"{stem}-{self.run}-{self.n}"

    @property
    def root(self):
        """The server's root URL (cloud: without /w/<ws>)."""
        if self.profile == "cloud":
            return self.url.split("/w/")[0]
        return self.url

    @property
    def ws(self):
        return self.url.split("/w/")[1].strip("/") if "/w/" in self.url else None

    def health(self):
        h = {"Authorization": f"Bearer {self.cfg.token}"} if self.profile == "cloud" else {}
        return http("GET", self.url + "/v1/health", headers=h, timeout=5)

    def wait_up(self, seconds=30):
        until = time.time() + seconds
        while time.time() < until:
            try:
                if self.health().status == 200:
                    return True
            except (OSError, urllib.error.URLError):
                pass
            time.sleep(0.3)
        return False

    # ---- raw calls
    def post_rpc(self, body, headers=None, timeout=70):
        h = {"X-State": "1"}
        h.update(headers or {})
        return http("POST", self.url + "/v1/rpc", body, h, timeout=timeout)

    def rpc(self, method, params=None, as_=None, headers=None, timeout=70, validate=True):
        """Call `method` as `as_` (a Caller: agent, operator, admin, or None = anonymous)."""
        h = dict(headers or {})
        if as_ is not None:
            h.update(as_.headers())
        p = dict(params or {})
        if as_ is not None:
            p = as_.fill(p)
        r = self.post_rpc({"method": method, "params": p}, h, timeout=timeout)
        if validate and self.schemas is not None:
            self.validate(method, p, r)
        return r

    def validate(self, method, params, r):
        s, rel = self.schemas.method(method, "params")
        if s is not None:
            e = self.schemas.errors(params, s, rel)
            if e:
                self.schema_errors.append((method, "params", e))
        if r.ok:
            s, rel = self.schemas.method(method, "result")
            if s is not None:
                e = self.schemas.errors(r.result, s, rel)
                if e:
                    self.schema_errors.append((method, "result", e))
        elif r.status in (200,) or not isinstance(r.json, dict) or "error" not in r.json:
            self.schema_errors.append((method, "envelope", [f"not an envelope: {r!r}"]))

    def ok(self, method, params=None, as_=None, **kw):
        r = self.rpc(method, params, as_, **kw)
        expect(r.ok, f"{method} {json.dumps(params)[:200]} failed: {r!r}")
        return r.result

    def hook(self, kind, payload, token=None, raw=None, process=None, headers=None):
        h = dict(headers or {})
        if process:
            h["X-State-Process"] = process
        if token:
            h["Authorization"] = f"Bearer {token}"
        body = raw if raw is not None else payload
        return http("POST", self.url + f"/v1/hook/{quote(kind)}", body, h)

    # ---- the log
    def log_after(self, since=0, limit=10000, as_=None):
        return self.ok("log.after", {"since": since, "limit": limit}, as_ or self.reader())

    def events_since(self, since, as_=None):
        out = []
        while True:
            r = self.log_after(since, as_=as_)
            out.extend(r["events"])
            if not r["events"]:
                return out
            since = r["events"][-1]["seq"]
            if since >= r["version"]:
                return out

    def version(self, as_=None):
        return self.log_after(10**15, 1, as_)["version"]

    def snapshot(self, as_=None):
        return self.ok("log.snapshot", {}, as_ or self.reader())

    # ---- callers
    def reader(self):
        """Someone who may read: anyone locally, an admin token in the cloud."""
        return Admin(self) if self.profile == "cloud" else Anonymous()

    def token(self, name, role):
        """A fresh token of this workspace (cloud), made by the admin."""
        name = self.uniq(name)
        r = self.rpc("token.create", {"name": name, "role": role}, Admin(self))
        expect(r.ok, f"token.create {role} failed: {r!r}")
        return r.result["token"], r.result["name"]

    def agent(self, kind="codex", session=None, cwd=None, machine=None, sub=None, parent=None):
        """A session known through a SessionStart hook ([HOOK-3]); with `parent` and `sub`, its subagent."""
        if parent is not None:
            kind, session, cwd, machine = parent.kind, parent.parent_session, cwd or parent.cwd, parent.machine
        return Agent.start(self, kind, session or self.uniq("sess"), cwd or f"/conformance/{self.run}", machine=machine, sub=sub)

    def operator(self):
        return Operator(self)


class Anonymous:
    def headers(self):
        return {}

    def fill(self, p):
        return p


class Admin:
    def __init__(self, srv):
        self.srv = srv

    def headers(self):
        return {"Authorization": f"Bearer {self.srv.cfg.token}"}

    def fill(self, p):
        return p


class Operator:
    """The human: the operator key (local) or an operator token (cloud)."""

    def __init__(self, srv, token=None):
        self.srv = srv
        if srv.profile == "cloud":
            self.token = token or srv.token("op", "operator")[0]
        else:
            if not srv.cfg.operator_key:
                raise Skip("needs the operator key (--operator-key or --operator-key-file)")
            self.token = None

    def headers(self):
        if self.token:
            return {"Authorization": f"Bearer {self.token}"}
        return {"X-State-Operator": self.srv.cfg.operator_key}

    def fill(self, p):
        p = dict(p)
        p.setdefault("kind", "human")
        return p


class Agent:
    """One session. In the cloud it speaks through an agent token of its own machine."""

    def __init__(self, srv, kind, session, cwd, token=None, token_name=None):
        self.srv, self.kind, self.session, self.cwd = srv, kind, session, cwd
        self.token, self.token_name = token, token_name
        self.id = hook_agent_id(kind, session)

    @classmethod
    def start(cls, srv, kind, session, cwd, machine=None, sub=None):
        token = name = None
        if srv.profile == "cloud":
            if machine is None:
                machine = srv.token("machine", "agent")
            token, name = machine
        payload = {"hook_event_name": "SessionStart", "session_id": session, "cwd": cwd}
        full = session
        if sub:
            payload["agent_id"] = sub
            payload["agent_type"] = "Explore"
            full = f"{session}/{sub}"
        a = cls(srv, kind, full, cwd, token, name)
        r = srv.hook(kind, payload, token)
        expect(r.status == 200, f"SessionStart hook for {kind} failed: {r!r}")
        a.parent_session = session
        a.sub = sub
        return a

    @property
    def machine(self):
        return (self.token, self.token_name)

    def headers(self):
        return {"Authorization": f"Bearer {self.token}"} if self.token else {}

    def fill(self, p):
        p = dict(p)
        p.setdefault("agent", self.id)
        return p

    def family(self):
        return (self.kind, self.session.split("/")[0])

    def hook(self, event, **fields):
        payload = {"hook_event_name": event, "session_id": self.parent_session, "cwd": self.cwd}
        if self.sub:
            payload["agent_id"] = self.sub
            payload["agent_type"] = "Explore"
        payload.update(fields)
        r = self.srv.hook(self.kind, payload, self.token)
        expect(r.status == 200, f"{event} hook failed: {r!r}")
        return r

    def claim(self, resources, **p):
        p["resources"] = resources if isinstance(resources, list) else [resources]
        return self.srv.ok("claim.acquire", p, self)

    def release(self, **p):
        return self.srv.ok("claim.release", p, self)

    def notifications(self):
        return self.srv.ok("notify.list", {}, self)


def parallel(fns):
    """Run the callables at once (released by one barrier); their results in order."""
    out = [None] * len(fns)
    errs = [None] * len(fns)
    gate = threading.Barrier(len(fns))

    def run(i, f):
        try:
            gate.wait()
            out[i] = f()
        except BaseException as e:  # noqa: BLE001 - reported to the caller
            errs[i] = e

    ts = [threading.Thread(target=run, args=(i, f)) for i, f in enumerate(fns)]
    for t in ts:
        t.start()
    for t in ts:
        t.join()
    for e in errs:
        if e is not None:
            raise e
    return out


def wait_for(cond, seconds, step=0.25):
    until = time.time() + seconds
    while True:
        v = cond()
        if v or time.time() >= until:
            return v
        time.sleep(step)


def now_ms():
    return int(time.time() * 1000)


def env_flag(name):
    return os.environ.get(name, "") not in ("", "0")


def quote(s):
    return urllib.parse.quote(s, safe="")
