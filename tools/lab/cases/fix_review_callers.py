"""Whom State credits a state_* call to, in the situations the live check (whose_calls.py) does not
reach: a restarted daemon, clients without hooks, channels, a wrapped MCP server. No models.
  STATE_LAB_BIN=... python3 tools/lab/cases/fix_review_callers.py --out DIR [--only C1,C2]"""
import argparse, json, os, pathlib, signal, subprocess, sys, threading, time
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import BIN, Daemon, Session, clean_env

ap = argparse.ArgumentParser()
ap.add_argument("--out", required=True)
ap.add_argument("--only", default="")
o = ap.parse_args()
OUT = pathlib.Path(o.out).resolve()


def setup(name):
    repo = OUT / name / "shop"
    (repo / "src").mkdir(parents=True)
    (repo / "src/a.js").write_text("export const a = 1;\n")
    subprocess.run("git init -qb main && git add -A && git -c user.name=l -c user.email=l@example.invalid commit -qm i", shell=True, cwd=repo, check=True)
    return repo, Daemon(OUT / name / "daemon")


def credited(d, title):
    """session of the agent a task with this title was created by"""
    who = {b["agent"]: b["session"] for _, _, k, _, b in d.events() if k == "agent_seen"}
    for _, _, k, _, b in d.events():
        if k == "task_created" and b["task"]["title"] == title:
            return who.get(b["task"]["created_by"], b["task"]["created_by"])
    return None


def task(s, title):
    s.mcp("state_task", {"action": "create", "title": title})


def restart(d):
    d.stop(signal.SIGKILL); d.start()  # (a SIGTERM waits for open long polls)


def c1(rounds=5):
    """two sessions with hooks; the daemon restarts; the one that acted earlier makes the first call"""
    repo, d = setup("C1")
    a, b = Session(repo, d.url, session="AAA"), Session(repo, d.url, session="BBB")
    a.start("a"); b.start("b")
    task(a, "a0"); task(b, "b0")
    out = {"before restart": (credited(d, "a0"), credited(d, "b0"))}
    first, second = [], []
    for i in range(1, rounds + 1):
        b.sh("true")          # B was active last
        restart(d)
        task(a, f"a{i}.1"); task(a, f"a{i}.2")   # labkit sends PostToolUse after each call, as Claude Code does
        first.append(credited(d, f"a{i}.1")); second.append(credited(d, f"a{i}.2"))
    out["A's first call after a restart is credited to"] = first
    out["A's second call"] = second
    a.end(); b.end(); d.stop()
    return out


def c2():
    """two clients without hooks (Gemini CLI); the daemon restarts"""
    repo, d = setup("C2")
    a, b = (Session(repo, d.url, kind="gemini", session=x, hooks=False) for x in ("g1", "g2"))
    for s, t in ((a, "a0"), (b, "b0"), (a, "a1"), (b, "b1")):
        task(s, t)
    out = {"before": [credited(d, t) for t in ("a0", "b0", "a1", "b1")]}
    restart(d)
    for i in range(2, 5):
        task(a, f"a{i}"); task(b, f"b{i}")
    out["after, g1's calls"] = [credited(d, f"a{i}") for i in range(2, 5)]
    out["after, g2's calls"] = [credited(d, f"b{i}") for i in range(2, 5)]
    a.end(); b.end(); d.stop()
    return out


class Channel:
    """an idle Claude Code session's MCP server with STATE_CHANNEL=1: what is pushed into it"""
    def __init__(self, s):
        self.got = []
        self.p = subprocess.Popen([str(BIN / "state"), "mcp", "claude"], cwd=s.cwd, env=clean_env(STATE_URL=s.url, STATE_PROCESS=s.process, STATE_CHANNEL=1, HOME=OUT), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "claude", "version": "0"}}}) + "\n"); self.p.stdin.flush()
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.p.stdout:
            m = json.loads(line)
            if m.get("method") == "notifications/claude/channel":
                self.got.append(m["params"]["content"])

    def close(self):
        self.p.stdin.close(); self.p.wait(5)


def c3():
    """two idle sessions with channels; the human writes to each, before and after a restart"""
    repo, d = setup("C3")
    a, b = Session(repo, d.url, session="AAA"), Session(repo, d.url, session="BBB")
    a.start("a"); b.start("b")
    ca, cb = Channel(a), Channel(b)
    ids = {b_["session"]: b_["agent"] for _, _, k, _, b_ in d.events() if k == "agent_seen"}
    time.sleep(1.5)
    out = {}
    for phase in ("before", "after"):
        if phase == "after":
            restart(d); time.sleep(12)
        for s in ("AAA", "BBB"):
            d.human("note.send", {"to": ids[s], "text": f"{phase}: for {s} only"})
            time.sleep(3)
        out[phase] = {"pushed into A": [x[:70] for x in ca.got], "pushed into B": [x[:70] for x in cb.got]}
        ca.got.clear(); cb.got.clear()
    ca.close(); cb.close(); d.stop(signal.SIGKILL)
    return out


def c5(rounds=5):
    """the MCP server behind a launcher that stays its parent (doppler run --, npx, uvx…): two agents, real process ids"""
    repo, d = setup("C5")
    agent = r'''
import json,os,subprocess,sys,time
BIN,sid,wrapped=sys.argv[1],sys.argv[2],sys.argv[3]=="1"
def hook(ev,**f):
    subprocess.run([BIN+"/state-hook","claude"],input=json.dumps({"hook_event_name":ev,"session_id":sid,"cwd":os.getcwd(),**f}),text=True,env={**os.environ,"CLAUDE_PID":str(os.getpid())},stdout=subprocess.DEVNULL)
cmd=[BIN+"/state","mcp","claude"]
if wrapped: cmd=[sys.executable,"-c","import subprocess,sys;sys.exit(subprocess.call(sys.argv[1:]))"]+cmd
m=subprocess.Popen(cmd,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,text=True)
def send(i,me,p):
    m.stdin.write(json.dumps({"jsonrpc":"2.0","id":i,"method":me,"params":p})+"\n"); m.stdin.flush(); m.stdout.readline()
send(0,"initialize",{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"c","version":"0"}})
hook("SessionStart")
for line in sys.stdin:
    t=line.strip()
    if t=="hook": hook("PostToolUse",tool_name="Bash",tool_input={"command":"ls"})
    else: send(1,"tools/call",{"name":"state_task","arguments":{"action":"create","title":t}})
    print("ok",flush=True)
m.stdin.close(); m.wait()
'''
    out = {}
    for wrapped in ("0", "1"):
        ps = {s: subprocess.Popen([sys.executable, "-c", agent, str(BIN), s + wrapped, wrapped], cwd=repo, env=clean_env(STATE_URL=d.url, HOME=OUT), stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) for s in ("AAA", "BBB")}
        do = lambda s, t: (ps[s].stdin.write(t + "\n"), ps[s].stdin.flush(), ps[s].stdout.readline())
        wrong = 0
        for i in range(rounds):
            for me, other in (("AAA", "BBB"), ("BBB", "AAA")):
                do(other, "hook"); do(me, f"{me}{wrapped}-{i}")
                wrong += credited(d, f"{me}{wrapped}-{i}") != me + wrapped
        out["behind a launcher" if wrapped == "1" else "started directly"] = f"{wrong} of {2 * rounds} calls credited to the wrong session"
        for p in ps.values():
            p.stdin.close(); p.wait(10)
    d.stop()
    return out


print("bin", BIN)
for k, f in {"C1": c1, "C2": c2, "C3": c3, "C5": c5}.items():
    if not o.only or k in o.only.split(","):
        print(f"\n== {k}: {f.__doc__}")
        for x, y in f().items():
            print(f"   {x}: {y}")
