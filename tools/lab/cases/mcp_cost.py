"""What each MCP tool's reply costs a model, in a busy workspace: 30 scripted agents in worktrees,
60 tasks, 40 notes, 20 decisions and one breaking change to a file 29 modules import. No model and
no money. One fresh agent and an operator then call every tool once; every reply goes to
DIR/<name>.txt and its size to the table (tokens as characters / 3.7).
  STATE_LAB_BIN=... python3 tools/lab/cases/mcp_cost.py --out DIR"""
import argparse
import json
import os
import pathlib
import random
import subprocess
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import BIN, Daemon, Session, clean_env

N = 30
GIT = "git -c user.name=lab -c user.email=lab@example.invalid"
a = argparse.ArgumentParser()
a.add_argument("--out", required=True)
W = pathlib.Path(a.parse_args().out).resolve()
W.mkdir(parents=True)
random.seed(7)


def sh(cmd, cwd):
    subprocess.run(cmd, shell=True, cwd=cwd, check=True, capture_output=True)


def project():
    repo = W / "shop"
    for d in ("src/lib", "migrations"):
        (repo / d).mkdir(parents=True)
    (repo / "src/lib/shared.ts").write_text("export function money(n: number): string { return '$' + n; }\nexport function tax(n: number): number { return n * 0.2; }\nexport const API = '/api/v1';\n")
    for i in range(N):
        n = (i + 1) % N
        (repo / f"src/m{i:02d}.ts").write_text(f"import {{ money }} from './lib/shared';\nimport {{ f{n} }} from './m{n:02d}';\nexport function f{i}(x: number): string {{ return money(x) + f{n}(x); }}\n")
    (repo / "migrations/001_init.sql").write_text("-- init\n")
    (repo / "package-lock.json").write_text("{}\n")
    sh(f"git init -qb main && git add -A && {GIT} commit -qm init", repo)
    for i in range(N + 1):
        sh(f"git worktree add -q ../w{i:02d} -b w{i:02d}", repo)


def team(url):
    kinds = ["claude"] * 20 + ["codex"] * 6 + ["gemini"] * 4
    ss = []
    for i, kind in enumerate(kinds):
        s = Session(W / f"w{i:02d}", url, kind=kind)
        s.start(f"Work package {i}: improve module m{i:02d} and its callers")
        ss.append(s)
    call = lambda i, tool, **args: ss[i].mcp(tool, args)
    ident = lambda reply: json.loads(reply.split("\n\n")[0])["id"]
    for i, s in enumerate(ss):
        call(i, "state_intend", text=f"Rework m{i:02d}: new error handling and tests", resources=[f"src/m{i:02d}.ts"])
    for i, s in enumerate(ss):
        f = f"src/m{i:02d}.ts"
        if i % 3 == 0:
            s.write(f, (W / f"w{i:02d}" / f).read_text().replace(f"f{i}(x: number)", f"f{i}(x: number, opts?: object)"))
        elif i % 3 == 1:
            s.edit(f, "return money(x)", "return 'x' + money(x)")
        if i % 2 == 0:
            s.sh(f"git add -A && {GIT} commit -qm 'work in progress' || true")
    ss[5].write("src/lib/shared.ts", "export function money(n: number, cur: string): string { return cur + n; }\nexport const API = '/api/v2';\n")
    ss[5].sh(f"git add -A && {GIT} commit -qm 'shared: money takes currency, drop tax'")
    topics = ["auth.session", "db.engine", "api.errors", "ui.state", "cache.policy", "logging", "i18n", "payments.provider", "search.engine", "ci.runner"]
    options = ["jwt", "postgres", "problem+json", "zustand", "lru", "pino", "icu", "stripe", "meili", "gha"]
    for d in range(20):
        t, choice = topics[d % 10], options[d % 10] if d < 17 else options[(d + 3) % 10]
        call(d * 7 % N, "state_decide", title=f"Use {choice} for {t}", rationale=f"We compared options for {t} in the {d}th review: {choice} is simplest to operate and the team knows it.", topic=t, choice=choice, scope=[f"src/m{d * 7 % N:02d}.ts"])
    ids = []
    for t in range(60):
        deps = random.sample(ids, 1) if ids and t % 5 in (2, 4) else []
        ids.append(ident(call(t % N, "state_task", action="create", format="json", title=f"Task {t}: {random.choice(['add tests for', 'refactor', 'document', 'harden', 'port'])} module m{t * 7 % N:02d}", detail="Acceptance: all existing tests pass and the module has no TODOs left.", deps=deps, resources=[f"src/m{t * 7 % N:02d}.ts"])))
    for k in range(0, 60, 2):
        r = call(k * 11 % N, "state_task", action="claim", id=ids[k], format="json")
        if k % 3 == 0 and '"claimed":true' in r:
            call(k * 11 % N, "state_task", action="update", id=ids[k], status="done", note="finished")
    for n in range(40):
        m = f"m{n * 5 % N:02d}"
        call(n * 3 % N, "state_remember", title=f"Fact {n}: module {m} behaves oddly with {random.choice(['empty input', 'large numbers', 'unicode', 'null'])}", body=f"While working on {m} I found that it returns an unformatted value when the input is edge-case; callers must pre-validate. Verified by a test in tests/{m}.test.ts.", anchors=[f"src/{m}.ts"], keywords=["edge", "validation"])
    call(3, "state_claim", resources=["migrations/002_orders.sql"], reason="orders table")
    call(4, "state_claim", resources=["package-lock.json"], reason="add dependency")
    call(5, "state_tell", text="shared.ts: money(n, cur) now takes a currency; tax() is removed. Update your callers.")
    call(7, "state_tell", to="w12", text="can you review my m07 change?")


class Operator:
    def __init__(self, d):
        env = clean_env(STATE_URL=d.url, STATE_DIR=d.dir / "data", HOME=d.dir / "home", STATE_PROCESS="lab-operator")
        self.p = subprocess.Popen([str(BIN / "state"), "mcp", "operator"], cwd=W / "shop", env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)

    def mcp(self, tool, args):
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}}) + "\n")
        self.p.stdin.flush()
        return json.loads(self.p.stdout.readline())["result"]["content"][0]["text"]


total = {}


def measure(name, who, tool, **args):
    text = who.mcp(tool, args)
    (W / f"{name.replace(' ', '_')}.txt").write_text(text)
    total[name] = len(text)
    print(f"{name:32} {len(text):7} chars {round(len(text) / 3.7):6} tokens", flush=True)
    return text


project()
with Daemon(W / "daemon") as d:
    team(d.url)
    me = Session(W / "w30", d.url)
    me.start("Fix the retry logic in the payment module")
    me.mcp("state_sync", {})
    w = lambda name, tool, **args: measure(name, me, tool, **args)
    for t in ("sync", "overview", "report", "digest"):
        w(t, f"state_{t}")
    w("sync since", "state_sync", since=0)
    w("intend", "state_intend", text="Add retry to payments", resources=["src/m12.ts"])
    w("claim migration", "state_claim", resources=["migrations/009_probe.sql"], reason="probe")
    w("claim code file", "state_claim", resources=["src/m13.ts"])
    w("claim denied", "state_claim", resources=["package-lock.json"], reason="probe")
    w("release", "state_release")
    w("release nothing", "state_release", ids=["c999"])
    w("task list", "state_task", action="list")
    w("task list done", "state_task", action="list", status="done")
    tid = json.loads(me.mcp("state_task", {"action": "create", "title": "Probe two", "format": "json"}).split("\n\n")[0])["id"]
    w("task create", "state_task", action="create", title="Probe task", detail="d")
    w("task claim", "state_task", action="claim", id=tid)
    w("task claim again", "state_task", action="claim", id="t1")
    w("task update", "state_task", action="update", id=tid, status="done", note="ok")
    w("task release", "state_task", action="release", id=tid)
    w("decide", "state_decide", title="Probe: use retries=3", rationale="keeps p99 low", topic="probe.retry", choice="3")
    w("remember", "state_remember", title="Probe fact retry", body="Payments retry is idempotent.", anchors=["src/m12.ts"])
    w("recall", "state_recall", query="module behaves oddly unicode")
    w("recall miss", "state_recall", query="zzzqqq")
    w("deps", "state_deps", resource="src/lib/shared.ts")
    w("link", "state_link", **{"from": "docs/probe.md", "to": "src/m01.ts"})
    w("tell", "state_tell", text="probe broadcast")
    op = Operator(d)
    o = lambda name, tool, **args: measure(f"op {name}", op, tool, **args)
    o("attention", "state_attention")
    o("attention all", "state_attention", all=True)
    o("search", "state_search", query="decided")
    o("agent", "state_agent", id="w05")
    o("file", "state_file", resource="src/lib/shared.ts")
    o("branch", "state_branch", branch="w05")
    o("watch", "state_watch", since=0, timeout_s=1)
    o("pause", "state_pause", id="w05", reason="probe")
    o("resume", "state_resume", id="w05")
    o("freeze", "state_freeze", resources=["migrations/*"], reason="probe", ttl_s=30)
    op.p.stdin.close()
(W / "sizes.json").write_text(json.dumps(total, indent=1))
