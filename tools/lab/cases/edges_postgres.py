"""A cloud server on Postgres and the first agent of each kind of client: an edge's push, a remote hook, a
remote RPC with an agent token. Private Postgres 14 in the run folder."""
import json, signal, subprocess, time, urllib.error
from edges_stand import *


class Pg:
    def __init__(self, folder):
        self.b, self.port, self.d = "/usr/lib/postgresql/14/bin", free_port(), str(folder)
        env = clean_env(LC_ALL="C")
        subprocess.run([f"{self.b}/initdb", "-D", self.d, "-U", "lab", "-A", "trust", "--no-sync"], env=env, check=True, stdout=subprocess.DEVNULL)
        self.p = subprocess.Popen([f"{self.b}/postgres", "-D", self.d, "-p", str(self.port), "-c", "listen_addresses=127.0.0.1", "-c", "unix_socket_directories="], env=env, stdout=open(self.d + ".log", "w"), stderr=subprocess.STDOUT)
        until(lambda: subprocess.run([f"{self.b}/pg_isready", "-h", "127.0.0.1", "-p", str(self.port), "-q"]).returncode == 0, 20, .2)
        subprocess.run([f"{self.b}/createdb", "-h", "127.0.0.1", "-p", str(self.port), "-U", "lab", "lab"], check=True)

    def q(self, sql):
        return subprocess.run([f"{self.b}/psql", "-h", "127.0.0.1", "-p", str(self.port), "-U", "lab", "-d", "lab", "-Atc", sql], capture_output=True, text=True).stdout.split("\n")[:-1]

    def stop(self):
        self.p.send_signal(signal.SIGINT); self.p.wait(20)


def http(url, path, token, body):
    r = urllib.request.Request(url + path, data=json.dumps(body).encode(), headers={"content-type": "application/json", "x-state": "1", "authorization": f"Bearer {token}"})
    try:
        with urllib.request.urlopen(r, timeout=10) as x: return f"{x.status} {x.read()[:120].decode()}"
    except urllib.error.HTTPError as e: return f"{e.code} {e.read()[:160].decode()}"
    except Exception as e: return f"{type(e).__name__}: {e}"


if __name__ == "__main__":
    d = fresh("postgres-" + BIN.name); o = origin(d / "git"); out = {"build": str(BIN)}
    pg = Pg(d / "pg")
    try:
        for case in ("edge", "hook", "rpc"):
            c = Cloud(d / f"cloud-{case}", ws=f"w{case}xx", env={"DATABASE_URL": f"postgres://lab@127.0.0.1:{pg.port}/lab"})
            t, res = c.token("ci", "agent"), []
            hook = {"hook_event_name": "UserPromptSubmit", "session_id": "s-1", "cwd": "/work", "prompt": "hello"}
            if case == "edge":
                A = Edge(d / "A", c, c.token("laptop"), clone(o, d / "a/shop")); s = A.session("a"); s.start("hello"); time.sleep(2)
                res.append(f"edge queue after 2 s: {A.queued()}")
            elif case == "hook": res.append("hook 1: " + http(c.url, "/v1/hook/claude", t, hook))
            else: res.append("rpc 1: " + http(c.url, "/v1/rpc", t, {"method": "intent.set", "params": {"text": "hi", "kind": "claude"}}))
            res.append("hook after: " + http(c.url, "/v1/hook/claude", t, {**hook, "session_id": "s-2"}))
            res.append("agent token rpc after: " + http(c.url, "/v1/rpc", t, {"method": "state.sync", "params": {"kind": "claude"}}))
            res.append("admin rpc after: " + http(c.url, "/v1/rpc", c.admin, {"method": "agents.list", "params": {}}))
            res.append("healthz: " + str(urllib.request.urlopen(f"http://127.0.0.1:{c.port}/healthz").status))
            if case == "edge":
                c.stop(); c.start(); time.sleep(7); res.append(f"edge queue after a server restart: {A.queued()}"); A.stop()
            c.stop(); log = (c.dir / "cloud.log").read_text()
            res.append(f"panics in the log: {log.count('panicked')}"); res.append([l for l in log.splitlines() if "Cannot start" in l or "cloud.rs" in l][:2])
            out[case] = res
    finally: pg.stop()
    print(json.dumps(out, indent=1))
