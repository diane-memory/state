"""Several machines on one machine: a cloud server, edges joined with `state join`, a TCP proxy with
bad network conditions on each edge's line, and clones of one repository. Used by edges_*.py."""
import asyncio
import json
import os
import pathlib
import random
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import BIN, Daemon, Session, clean_env, free_port, rpc  # noqa: E402

RUNS = pathlib.Path(os.environ.get("EDGES_RUNS") or tempfile.mkdtemp(prefix="edges-"))
CTRL = str(BIN / "state")


class Proxy(threading.Thread):
    """TCP proxy. mode: ok | refuse (connections reset, new ones refused at once) | stall (bytes
    wait on every connection, nothing closes; they arrive when the line heals, as TCP resends them) |
    mute (only replies wait) | stall_old (connections open at the switch are dead,
    new ones work: a laptop that slept, a changed Wi-Fi) | cut_reply (requests arrive, replies of
    pushes are cut: lost acknowledgements). delay: one way, seconds (lo, hi)."""

    def __init__(self, target, delay=(0, 0)):
        super().__init__(daemon=True)
        self.target, self.delay, self.mode, self.port = target, delay, "ok", free_port()
        self.conns, self.gen, self.opened = set(), 0, 0
        self.bytes = [0, 0]
        self.cut_every, self.replies = 0, 0
        self.loop = asyncio.new_event_loop()
        self.up = threading.Event()
        self.start()
        self.up.wait()

    def run(self):
        asyncio.set_event_loop(self.loop)
        self.loop.run_until_complete(asyncio.start_server(self.client, "127.0.0.1", self.port))
        self.up.set()
        self.loop.run_forever()

    def set(self, mode):
        def go():
            self.mode = mode
            self.gen += 1
            if mode == "refuse":
                for w in list(self.conns):
                    w.transport.abort()
        self.loop.call_soon_threadsafe(go)
        time.sleep(0.05)

    async def client(self, r, w):
        self.opened += 1
        if self.mode == "refuse":
            w.transport.abort()
            return
        gen = self.gen
        try:
            r2, w2 = await asyncio.open_connection("127.0.0.1", self.target)
        except OSError:
            w.transport.abort()
            return
        for x in (w, w2):
            self.conns.add(x)
        await asyncio.gather(self.pipe(r, w2, gen, 0, w), self.pipe(r2, w, gen, 1, w2), return_exceptions=True)
        for x in (w, w2):
            self.conns.discard(x)
            x.close()

    async def pipe(self, r, w, gen, way, other):
        q = asyncio.Queue()

        async def send():
            while True:
                at, data = await q.get()
                await asyncio.sleep(max(0, at - time.monotonic()))
                # a dead line swallows everything, the FIN too
                while self.mode == "stall" or (self.mode == "mute" and way == 1):
                    await asyncio.sleep(0.02)
                while self.mode == "stall_old" and gen < self.gen:
                    if data is None:
                        await asyncio.sleep(0.2)
                    else:
                        data = b""
                        break
                if data is None:
                    w.close()
                    return
                if data:
                    self.bytes[way] += len(data)
                    w.write(data)
                    await w.drain()
        t = asyncio.ensure_future(send())
        last = 0
        try:
            while True:
                data = await r.read(65536)
                last = max(last, time.monotonic() + random.uniform(*self.delay))
                if not data:
                    q.put_nowait((last, None))
                    break
                if way == 1 and self.cut_every:
                    self.replies += 1
                    if self.replies % self.cut_every == 0:
                        w.transport.abort()
                        other.transport.abort()
                        break
                q.put_nowait((last, data))
        except (ConnectionError, OSError):
            q.put_nowait((0, None))
        await t


class Cloud:
    def __init__(self, folder, ws="team", env=None, bin=BIN):
        self.dir, self.port, self.ws, self.env, self.bin = pathlib.Path(folder), free_port(), ws, env or {}, pathlib.Path(bin)
        self.dir.mkdir(parents=True, exist_ok=True)
        self.url = f"http://127.0.0.1:{self.port}/w/{ws}"
        self.admin = [l.split()[1] for l in self.cli("init", ws).splitlines() if l.startswith("admin")][0]
        self.start()

    def e(self):
        return clean_env(HOME=self.dir, STATE_DIR=self.dir / "data", STATE_ADDR=f"127.0.0.1:{self.port}", STATE_PUBLIC_URL=f"http://127.0.0.1:{self.port}", **self.env)

    def cli(self, *a):
        p = subprocess.run([str(self.bin / "state"), "cloud", *a], env=self.e(), capture_output=True, text=True)
        return p.stdout + p.stderr

    def token(self, name, role="operator"):
        return self.cli("token", self.ws, name, role).strip()

    def start(self):
        self.proc = subprocess.Popen([str(self.bin / "state"), "serve", "--cloud"], env=self.e(), stdout=open(self.dir / "cloud.log", "a"), stderr=subprocess.STDOUT, start_new_session=True)
        wait_http(f"http://127.0.0.1:{self.port}/healthz")

    def stop(self, sig=signal.SIGTERM):
        if self.proc.poll() is None:
            self.proc.send_signal(sig)
            try:
                self.proc.wait(15)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()

    def rpc(self, method, params=None, token=None, timeout=30):
        return rpc(self.url, method, params or {}, {"authorization": f"Bearer {token or self.admin}"}, timeout)

    def events(self):
        db = sqlite3.connect(f"file:{self.dir}/data/ws/{self.ws}/state.db?mode=ro", uri=True)
        return [(s, t, k, a, json.loads(b)) for s, t, k, a, b in db.execute("SELECT seq, ts, kind, actor, body FROM events ORDER BY seq")]


def wait_http(url, secs=20):
    until = time.time() + secs
    while time.time() < until:
        try:
            urllib.request.urlopen(url, timeout=1).read()
            return
        except OSError:
            time.sleep(0.05)
    raise RuntimeError(f"no answer from {url}")


class Edge:
    """One machine: `state join` in a clone, then `state serve`."""

    def __init__(self, folder, cloud, token, clone, delay=(0, 0), env=None, joined=True, proxy=None, bin=BIN):
        self.dir, self.cloud, self.tok, self.clone, self.env, self.bin = pathlib.Path(folder), cloud, token, str(clone), env or {}, pathlib.Path(bin)
        (self.dir / "home").mkdir(parents=True, exist_ok=True)
        self.proxy = proxy or Proxy(cloud.port, delay)
        self.upstream = f"http://127.0.0.1:{self.proxy.port}/w/{cloud.ws}"
        self.port = free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.joined, self.proc = joined, None
        if joined:
            print(self.join(token), file=open(self.dir / "join.log", "w"))
        self.start()

    def e(self, **x):
        return clean_env(HOME=self.dir / "home", STATE_DIR=self.dir / "data", STATE_ADDR=f"127.0.0.1:{self.port}", **self.env, **x)

    def join(self, token):
        p = subprocess.run([str(self.bin / "state"), "join", f"{self.upstream}#token={token}"], env=self.e(), cwd=self.clone, capture_output=True, text=True)
        return p.stdout + p.stderr

    def start(self, wait=True):
        args = ["serve"] if self.joined else ["serve", "--upstream", self.upstream, "--token", self.tok]
        self.proc = subprocess.Popen([str(self.bin / "state"), *args], env=self.e(), stdout=open(self.dir / "edge.log", "a"), stderr=subprocess.STDOUT, start_new_session=True)
        wait_http(self.url + "/v1/health")
        if wait:
            time.sleep(0.6 + 4 * self.proxy.delay[1])

    def stop(self, sig=signal.SIGTERM):
        if self.proc and self.proc.poll() is None:
            self.proc.send_signal(sig)
            try:
                self.proc.wait(15)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait()

    def session(self, name, cwd=None, **kw):
        return Session(cwd or self.clone, self.url, bin=self.bin, log=str(self.dir / f"{name}.jsonl"), **kw)

    def queued(self):
        n = 0
        for f in (self.dir / "data/edge").glob("*/outbox.db"):
            n += sqlite3.connect(f"file:{f}?mode=ro", uri=True).execute("SELECT count(*) FROM outbox").fetchone()[0]
        return n

    def rpc(self, method, params=None, timeout=70, human=False):
        h = {"x-state-cwd": self.clone}
        if human:
            h["x-state-operator"] = (self.dir / "data/operator.token").read_text().strip()
        return rpc(self.url, method, params or {}, h, timeout)

    def log(self):
        return (self.dir / "edge.log").read_text()


FILES = {
    "package.json": '{"name":"shop","version":"1.0.0"}\n',
    "src/price.ts": "export function price(a: number): number {\n  return a * 2;\n}\n",
    "src/cart.ts": 'import { price } from "./price";\nexport function total(xs: number[]): number {\n  return xs.map(price).reduce((a, b) => a + b, 0);\n}\n',
    "src/user.ts": "export function user(id: string): string {\n  return id;\n}\n",
    "migrations/001.sql": "create table a(id int);\n",
}


def sh(cwd, *a, **k):
    env = clean_env(HOME=os.environ["HOME"], GIT_AUTHOR_NAME="lab", GIT_AUTHOR_EMAIL="lab@example.com", GIT_COMMITTER_NAME="lab", GIT_COMMITTER_EMAIL="lab@example.com", GIT_CONFIG_GLOBAL="/dev/null")
    p = subprocess.run(a, cwd=str(cwd), env=env, capture_output=True, text=True)
    if p.returncode:
        raise RuntimeError(f"{a}: {p.stderr}")
    return p.stdout


def origin(folder, files=None):
    d = pathlib.Path(folder)
    seed = d / "seed"
    seed.mkdir(parents=True)
    sh(seed, "git", "init", "-q", "-b", "main")
    for f, t in (files or FILES).items():
        (seed / f).parent.mkdir(parents=True, exist_ok=True)
        (seed / f).write_text(t)
    sh(seed, "git", "add", "-A")
    sh(seed, "git", "commit", "-qm", "seed")
    sh(d, "git", "clone", "-q", "--bare", "seed", "origin.git")
    return d / "origin.git"


def clone(orig, to, url="git@github.com:acme/shop.git"):
    """A clone whose `origin` is `url`, while git really talks to the local bare repository."""
    to = pathlib.Path(to)
    to.parent.mkdir(parents=True, exist_ok=True)
    sh(to.parent, "git", "clone", "-q", str(orig), to.name)
    sh(to, "git", "config", f"url.{orig}.insteadOf", url)
    sh(to, "git", "config", "remote.origin.url", url)
    sh(to, "git", "config", "user.name", "lab")
    sh(to, "git", "config", "user.email", "lab@example.com")
    return to


def fresh(name):
    d = RUNS / name
    shutil.rmtree(d, ignore_errors=True)
    d.mkdir(parents=True)
    return d


def until(fn, secs=30, every=0.05):
    t = time.time()
    while time.time() - t < secs:
        v = fn()
        if v:
            return time.time() - t, v
        time.sleep(every)
    return None, None


def pct(v, p):
    s = sorted(v)
    return round(s[min(len(s) - 1, int(p * (len(s) - 1) + 0.5))], 1) if s else None


class Clock:
    """A machine's clock (LD_PRELOAD shim edges_clock.c): `at(minutes)` sets how far it is off."""
    so = None

    def __init__(self, folder, name):
        if Clock.so is None:
            Clock.so = RUNS / "edges_clock.so"
            subprocess.run(["gcc", "-shared", "-fPIC", "-O2", "-o", str(Clock.so), str(pathlib.Path(__file__).with_name("edges_clock.c")), "-ldl"], check=True)
        self.f = pathlib.Path(folder) / f"clock-{name}"
        self.at(0)
        self.env = {"LD_PRELOAD": str(Clock.so), "EDGES_CLOCK": str(self.f)}

    def at(self, minutes):
        t = self.f.with_suffix(".new")
        t.write_text(str(int(minutes * 60000)))
        t.rename(self.f)
        time.sleep(0.06)
