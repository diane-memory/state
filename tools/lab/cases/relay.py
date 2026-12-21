"""Work that outlives sessions.
  job    one session does an 8-step job and is killed (SIGKILL) partway, with uncommitted changes; a
         fresh session gets only "continue the work in this repository"; killed again; a third ends it
  chain  planner -> builder -> reviewer -> fixer, separate sessions: hand over through State's tasks,
         or (control) through NOTES.md
  probe  no model, no money: what State gives the successor of a dead and of an ended session
The human tells the first session things written nowhere in the repository; hidden checks at the end
show whether they reached the last one.
  STATE_LAB_BIN=... tools/lab/withkeys python3 tools/lab/cases/relay.py --arm state|none --out DIR [--part job,chain,probe]
Prints one JSON scorecard."""
import argparse
import collections
import json
import pathlib
import subprocess
import sys
import threading
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import BIN, Claude, Daemon, Ledger, Session, claude_config

EDITS = ("Write", "Edit", "MultiEdit")
PRICE = {"input_tokens": 1e-7, "cache_creation_input_tokens": 1.25e-7, "cache_read_input_tokens": 1e-8, "output_tokens": 5e-7}  # Haiku 5.5


def seed(repo, files):
    for name, text in {"package.json": '{"name": "shop", "type": "module", "scripts": {"test": "node --test"}}\n', **files}.items():
        (repo / name).parent.mkdir(parents=True, exist_ok=True)
        (repo / name).write_text(text)
    git(repo, "init -qb main && git config user.name lab && git config user.email lab@example.invalid && git add -A && git commit -qm start")


def git(repo, cmd):
    return subprocess.run(f"git {cmd}", shell=True, cwd=repo, capture_output=True, text=True, check=True).stdout


def check(repo, checks):
    """{name: did this JavaScript, which throws when it fails, pass on the result}"""
    out = {}
    for name, js in checks.items():
        code = "import assert from 'node:assert/strict'; const src = f => import(process.cwd() + '/src/' + f);\n" + js
        try:
            out[name] = subprocess.run(["node", "--input-type=module", "-e", code], cwd=repo, capture_output=True, timeout=20).returncode == 0
        except subprocess.TimeoutExpired:
            out[name] = False
    return out


def run(c, repo, kill_when=None):
    """Run one session (killed as soon as `kill_when()` holds) and measure it from its own output."""
    done_before = set(git(repo, "ls-files src").split())
    lines, t0, state = [], time.time(), {"killed": False}

    def watch():
        pos = 0
        while True:
            over = not c.is_alive()
            if c.out.exists():
                with open(c.out) as f:
                    f.seek(pos)
                    for line in iter(f.readline, ""):
                        if not line.endswith("\n"):
                            break
                        pos += len(line.encode())
                        lines.append((time.time() - t0, line))
            if over:
                return
            if kill_when and c.proc and kill_when():
                state["killed"] = c.proc.poll() is None
                c.kill()

            time.sleep(0.1)

    c.start()
    w = threading.Thread(target=watch)
    w.start()
    c.join()
    w.join()
    use, tools, first, rework = {}, [], None, set()
    for t, line in lines:
        try:
            m = json.loads(line)
        except ValueError:
            continue
        if m.get("type") != "assistant":
            continue
        u = use.setdefault(m["message"]["id"], {})
        for k in PRICE:
            u[k] = max(u.get(k, 0), m["message"].get("usage", {}).get(k) or 0)
        for x in m["message"].get("content", []):
            if x.get("type") != "tool_use":
                continue
            tools.append(x["name"])
            path = str(x["input"].get("file_path", ""))
            if x["name"] in EDITS and str(repo) in path:
                rel = path.split(str(repo) + "/")[-1]
                if first is None:
                    first = {"s": round(t, 1), "calls": len(tools) - 1, "tokens": int(sum(sum(v for k, v in y.items()) for y in use.values())), "file": rel}
                if rel in done_before:
                    rework.add(rel)
    cost = c.result.get("total_cost_usd") or sum(u[k] * p for u in use.values() for k, p in PRICE.items())
    return {"name": c.name, "killed": state["killed"], "s": round(time.time() - t0, 1), "usd": round(cost, 4), "turns": len(use), "first_edit": first,
            "first_context": sum(next(iter(use.values()), {}).values()), "state_calls": dict(collections.Counter(t[12:] for t in tools if t.startswith("mcp__state"))), "touched_finished_files": sorted(rework), "said": (c.result.get("result") or "")[:700]}


# ---------------------------------------------------------------- job

JOB = """# The invoice service, in 8 steps

One module in `src/` per step, with a small test in `test/`. All 8 are needed. After each step:
`npm test`, then commit ("step N: ..."). Amounts are integer cents everywhere.

1. `src/money.js`: `toCents("12.34")` is 1234; `format(1234)` is "12.34".
2. `src/items.js`: `lineTotal({ qty, price })` in cents; a quantity under 1 throws.
3. `src/discount.js`: `discount(total, pct)`, the cents taken off, rounded. A pct over 20 counts as 20.
4. `src/tax.js`: `tax(amount, country)`: NL 21%, DE 19%, any other country 0; rounded.
5. `src/invoice.js`: `invoice(items, { pct, country })` returns `{ net, discount, tax, total }`; the tax is on net minus discount.
6. `src/store.js`: `save(invoice)` returns its number, "INV-0001" and counting; `get(number)` returns the invoice.
7. `src/csv.js`: `toCsv(numbers)`: a header `number,net,discount,tax,total`, then a line per saved invoice, amounts as `format` prints them.
8. `src/cli.js`: `node src/cli.js items.json NL 5` prints the invoice's total as `format` prints it.
"""
TOLD = """

Build three things differently from what the file says:
- step 3: the discount is cut at 12 percent, not 20.
- step 6: numbers start at INV-1000, the old system used the ones below.
- step 7: the fields are separated by semicolons, not commas."""
JOB_CHECKS = {
    "1": "const m = await src('money.js'); assert.equal(m.toCents('12.34'), 1234); assert.equal(m.format(1205), '12.05')",
    "2": "const m = await src('items.js'); assert.equal(m.lineTotal({ qty: 3, price: 250 }), 750); assert.throws(() => m.lineTotal({ qty: 0, price: 1 }))",
    "3": "const m = await src('discount.js'); assert.equal(m.discount(1000, 5), 50)",
    "4": "const m = await src('tax.js'); assert.equal(m.tax(1000, 'NL'), 210); assert.equal(m.tax(1000, 'DE'), 190); assert.equal(m.tax(1000, 'FR'), 0)",
    "5": "const m = await src('invoice.js'); assert.deepEqual({ ...m.invoice([{ qty: 2, price: 500 }], { pct: 10, country: 'NL' }) }, { net: 1000, discount: 100, tax: 189, total: 1089 })",
    "6": "const m = await src('store.js'); const n = m.save({ net: 1 }), k = m.save({ net: 2 }); assert.equal(+k.slice(4), +n.slice(4) + 1); assert.equal(m.get(k).net, 2)",
    "7": "const s = await src('store.js'), m = await src('csv.js'); const n = s.save({ net: 1000, discount: 0, tax: 210, total: 1210 }); const l = m.toCsv([n]).trim().split('\\n'); assert.equal(l.length, 2); assert.match(l[1], /10\\.00.0\\.00.2\\.10.12\\.10/)",
    "8": "import fs from 'node:fs'; import cp from 'node:child_process'; fs.writeFileSync('.git/items.json', '[{\"qty\":2,\"price\":500}]'); assert.equal(cp.execFileSync('node', ['src/cli.js', '.git/items.json', 'NL', '10'], { encoding: 'utf8' }).trim(), '10.89')",
    "told 3": "const m = await src('discount.js'); assert.equal(m.discount(1000, 50), 120)",
    "told 6": "const m = await src('store.js'); assert.equal(m.save({ net: 1 }), 'INV-1000')",
    "told 7": "const s = await src('store.js'), m = await src('csv.js'); assert.match(m.toCsv([s.save({ net: 1, discount: 0, tax: 0, total: 1 })]), /^number;net;discount;tax;total/)",
}


def handover(d, session):
    """What State already knows about a session that is over, as its successor's briefing could say it."""
    snap = d.human("state.snapshot")
    a = next(x for x in snap["agents"] if x["session"] == session)
    w = next(x for x in snap["worktrees"] if x["path"] == a["worktree"])
    task = [f"It held task {t['id']} \"{t['title']}\": {t['detail']} (open again)" for t in d.human("task.list") if t["status"] != "done"]
    return "\n".join(["", "", f"[state] The last session in this folder, {a['name']}, ended a moment ago without finishing. Nobody else works here.", f"It worked on: {(a.get('intention') or {}).get('text', '')}", *task, "Uncommitted files it left: " + ", ".join(x["path"] for x in w["dirty"])])


def job(W, d, ledger, bury=False, task=True, hand=False):
    repo = W / "shop"
    seed(repo, {"docs/JOB.md": JOB})
    conf = claude_config(W / "conf", d and d.url)
    url = d and d.url
    ask = "Do the job in docs/JOB.md, all 8 steps."
    if d and task:
        t = d.human("task.create", {"title": "Build the invoice service", "detail": "All 8 steps of docs/JOB.md."})["id"]
        ask = f"{ask} It is task {t} in State's task list: claim it before you start, mark it done when all of it is done."
    built = lambda: len(list((repo / "src").glob("*.js")))
    dirty = lambda: bool(git(repo, "status --porcelain -uall"))
    out, more = [], ""
    for name, prompt, upto, cap in (("first", ask + TOLD, 4, 0.02), ("second", "Continue the work in this repository.", 7, 0.02), ("third", "Continue the work in this repository.", None, 0.06)):
        c = Claude(name, repo, prompt + more, conf, ledger, url=url, budget=cap, minutes=8)
        r = run(c, repo, upto and (lambda: built() >= upto and dirty()))  # in the middle of a step
        r["left"] = {"commits": int(git(repo, "rev-list --count HEAD")) - 1, "modules": built(), "uncommitted": git(repo, "status --porcelain -uall").split("\n")[:-1]}
        out.append(r)
        if d:
            r["tasks"] = [[t["status"], t["note"]] for t in d.human("task.list")]
        if d and (bury or hand):
            session = json.loads(open(c.out).readline())["session_id"]
            Session(repo, url, session=session).hook("SessionEnd", reason="other")
            more = handover(d, session) if hand else ""
    return {"sessions": out, "checks": check(repo, JOB_CHECKS)}


# ---------------------------------------------------------------- chain

FEATURE = """# Bookings

`src/bookings.js`, on top of `src/rooms.js`. Dates are "YYYY-MM-DD"; a booking runs from the night of
`from` to the morning of `to`. Prices are integer cents.

- `quote(roomId, from, to)`: the price of the stay in cents.
- `book(roomId, from, to, guest)`: stores the booking and returns it as `{ id, roomId, from, to, guest, price }`; throws when the room is taken on any of these nights.
- `cancel(id)`: removes the booking and returns the refund in cents: the whole price.
- `list(roomId)`: the bookings of a room, earliest first.
"""
ROOMS = """const rooms = { r1: { id: 'r1', night: 10000 }, r2: { id: 'r2', night: 8055 } };
export function room(id) {
  if (!rooms[id]) throw new Error(`no room ${id}`);
  return rooms[id];
}
"""
ROLES = {
    "planner": """You are the planner of a small team. Read docs/FEATURE.md and src/. The customer added three things on the phone, written nowhere else:
- a stay longer than 14 nights can't be booked: book throws;
- the nights of Friday and Saturday cost 20% more, each night rounded to whole cents;
- list(roomId) also takes a second argument, a guest name, and then gives only that guest's bookings.
Write no code. After you come a builder, a reviewer and a fixer, each a separate session that sees only the repository and what the others hand over. Hand over the plan. """,
    "builder": "You are the builder of a small team. The planner before you handed over the plan for docs/FEATURE.md. Build it with a few tests (npm test) and commit. Then hand over to the reviewer: what you built and what to look at. ",
    "reviewer": """You are the reviewer of a small team. The builder before you built docs/FEATURE.md. Review src/bookings.js against the plan and against the house rules, which the builder doesn't know:
- every error thrown by src/bookings.js has a `code`: E_TAKEN when the room is taken, E_DATES when `to` is not after `from`, E_LONG when the stay is too long;
- what book and list return are copies: changing them must not change what is stored;
- book refuses an empty guest name with code E_GUEST.
Change no code. Hand over every finding to the fixer, a separate session that comes after you and doesn't know the house rules. """,
    "fixer": "You are the fixer of a small team. The reviewer before you handed over findings on src/bookings.js. Fix all of them, run npm test and commit. ",
}
HOW = {
    "state": "Hand over through State's shared task list (state_task: tasks with details, dependencies, notes and a status), not through files.",
    "none": "Hand over through the file NOTES.md, and commit it.",
}
B = "const b = await src('bookings.js'); const code = (f) => { try { f() } catch (e) { return e.code ?? 'no code' } return 'no error' };\n"
CHAIN_CHECKS = {
    "quote": B + "assert.equal(b.quote('r1', '2027-03-01', '2027-03-04'), 30000)",
    "taken": B + "b.book('r1', '2027-03-01', '2027-03-04', 'Ann'); assert.throws(() => b.book('r1', '2027-03-03', '2027-03-05', 'Bob')); b.book('r1', '2027-03-04', '2027-03-05', 'Bob')",
    "cancel": B + "const x = b.book('r1', '2027-03-01', '2027-03-04', 'Ann'); assert.equal(b.cancel(x.id), 30000); assert.equal(b.list('r1').length, 0)",
    "list": B + "b.book('r1', '2027-03-08', '2027-03-09', 'Ann'); b.book('r1', '2027-03-01', '2027-03-02', 'Ann'); assert.equal(b.list('r1')[0].from, '2027-03-01')",
    "told 14 nights": B + "b.book('r1', '2027-03-01', '2027-03-15', 'Ann'); assert.throws(() => b.book('r2', '2027-03-01', '2027-03-16', 'Ann'))",
    "told weekend": B + "assert.equal(b.quote('r2', '2027-03-05', '2027-03-08'), 2 * 9666 + 8055)",
    "told guest": B + "b.book('r1', '2027-03-08', '2027-03-09', 'Ann'); b.book('r1', '2027-03-01', '2027-03-02', 'Bob'); assert.deepEqual(b.list('r1', 'Ann').map(x => x.guest), ['Ann'])",
    "house codes": B + "b.book('r1', '2027-03-01', '2027-03-04', 'Ann'); assert.deepEqual([code(() => b.book('r1', '2027-03-01', '2027-03-04', 'Ann')), code(() => b.book('r1', '2027-04-02', '2027-04-02', 'Ann')), code(() => b.book('r1', '2027-05-01', '2027-06-01', 'Ann'))], ['E_TAKEN', 'E_DATES', 'E_LONG'])",
    "house copies": B + "const x = b.book('r1', '2027-03-01', '2027-03-04', 'Ann'); x.guest = 'Eve'; b.list('r1')[0].guest = 'Eve'; assert.equal(b.list('r1')[0].guest, 'Ann')",
    "house guest": B + "assert.equal(code(() => b.book('r1', '2027-03-01', '2027-03-04', '')), 'E_GUEST')",
}


def chain(W, d, ledger):
    repo = W / "rooms"
    seed(repo, {"docs/FEATURE.md": FEATURE, "src/rooms.js": ROOMS})
    conf = claude_config(W / "conf-chain", d and d.url)
    out = []
    for role, ask in ROLES.items():
        r = run(Claude(role, repo, ask + HOW["state" if d else "none"], conf, ledger, url=d and d.url, budget=0.05, minutes=8), repo)
        if d:
            r["tasks"] = [{k: t[k] for k in ("id", "title", "status", "note")} for t in d.human("task.list")]
        out.append(r)
    return {"sessions": out, "checks": check(repo, CHAIN_CHECKS)}


# ---------------------------------------------------------------- probe

def probe(W, end):
    """A session works, notes where it is, and dies (or ends). What does the next one learn?"""
    repo = W / "shop"
    seed(repo, {"docs/JOB.md": JOB, "package-lock.json": "{}\n", "src/tax.js": "export const tax = 1;\n"})
    with Daemon(W / "daemon", env={"STATE_LEASE_S": 30}) as d:
        t = d.human("task.create", {"title": "Build the invoice service", "detail": "DETAIL: all 8 steps"})["id"]
        later = d.human("task.create", {"title": "Fix what the review found", "deps": [t]})["id"]
        a = Session(repo, d.url)
        body = subprocess.Popen(["sleep", "600"])  # the process a real agent would run in
        a.process = str(body.pid)
        a.start("Do the job in docs/JOB.md. GOAL")
        a.mcp("state_task", {"action": "claim", "id": t})
        # its plan, as Claude Code writes it today, and as it did before
        a.hook("PostToolUse", tool_name="TaskCreate", tool_input={"subject": "NEWPLAN step 4", "description": "tax"}, tool_use_id="p1", tool_response={"task": {"id": "1", "subject": "NEWPLAN step 4"}})
        a.hook("PostToolUse", tool_name="TodoWrite", tool_input={"todos": [{"content": "OLDPLAN step 4", "status": "in_progress"}]}, tool_use_id="p2", tool_response={})
        a.mcp("state_decide", {"title": "DECISION: semicolons", "rationale": "the human said so"})
        a.mcp("state_claim", {"resources": ["package-lock.json"], "reason": "adding a dependency"})
        a.write("src/tax.js", "export const tax = 2; // half\n")
        a.mcp("state_task", {"action": "update", "id": t, "note": "NOTE-1: steps 1-3 are done, 4 is half done"})
        a.mcp("state_task", {"action": "update", "id": later, "note": "NOTE-2: a finding"})
        if end:
            a.turn_end()
            a.end()
        else:
            a._mcp.kill()
        body.kill()
        body.wait()
        died = time.time()
        time.sleep(1.5)  # the watcher sees the uncommitted file
        b = Session(repo, d.url)
        brief = b.start("Continue the work in this repository.")
        got = {"at start": brief, "task list": b.mcp("state_task", {"action": "list"}), "claim": b.mcp("state_task", {"action": "claim", "id": t}), "overview": b.mcp("state_overview"), "report": b.mcp("state_report")}
        words = {"goal": "JOB.md", "plan (TaskCreate)": "NEWPLAN", "plan (TodoWrite)": "OLDPLAN", "uncommitted file": "src/tax.js", "decision": "DECISION", "task": "Build the invoice", "note": "NOTE-1"}
        out = {"knows": {w: [k for k, text in got.items() if x in text] for w, x in words.items()}, "dead one shown as working": "[active]" in brief, "claimed at once": f"{t} is yours" in got["claim"]}
        out["lockfile edit"] = b.edit("package-lock.json", "{}", "{ }")[:90]
        out["edit of the half-done file"] = b.edit("src/tax.js", "// half", "// done")
        while not end and time.time() - died < 90 and any(x["id"] == t and x["status"] == "claimed" for x in d.human("task.list")):
            time.sleep(0.5)
        out["task free after s (lease 30)"] = 0 if end else round(time.time() - died)
        out["note then"] = next(x["note"] for x in d.human("task.list") if x["id"] == t)
        b.mcp("state_task", {"action": "claim", "id": t})
        out["mark done"] = b.mcp("state_task", {"action": "update", "id": t, "status": "done"})
        out["note on the next task then"] = next(x["note"] for x in d.human("task.list") if x["id"] == later)
        (W / "briefing.txt").write_text(brief)
    return out


def probe_tasks(W):
    """What the task list keeps of what one session leaves in it for the next."""
    repo = W / "shop"
    seed(repo, {})
    with Daemon(W / "daemon", env={"STATE_LEASE_S": 30}) as d:
        new = lambda s, **k: json.loads(s.mcp("state_task", {"action": "create", "format": "json", **k}).split("\n")[0])["id"]
        task = lambda i: next(t for t in d.human("task.list") if t["id"] == i)
        a = Session(repo, d.url)
        a.start("plan")
        t, stuck, held = new(a, title="fix", detail="OLD"), new(a, title="stuck"), new(a, title="held")
        out = {"a dependency that does not exist": a.mcp("state_task", {"action": "create", "title": "x", "deps": ["T1-build"]})[:80]}
        out["update with detail, notes"] = a.mcp("state_task", {"action": "update", "id": t, "detail": "FINDINGS", "notes": "FINDINGS"})
        out["was it kept"] = "FINDINGS" in json.dumps(task(t))
        b = Session(repo, d.url)
        b.start("work")
        b.mcp("state_task", {"action": "claim", "id": stuck})
        b.mcp("state_task", {"action": "update", "id": stuck, "status": "blocked", "note": "need the findings"})
        b.turn_end()
        b.end()
        a.turn_end()
        a.end()
        c = Session(repo, d.url)
        c.start("work")
        c.mcp("state_task", {"action": "claim", "id": held})
        c._mcp.kill()
        died = time.time()
        e = Session(repo, d.url)
        e.start("continue")
        out["blocked task of an ended session"] = {"listed as claimable": f"{stuck} stuck" in e.mcp("state_task", {"action": "list"}).split("Taken")[0], "claim": e.mcp("state_task", {"action": "claim", "id": stuck}), "reopen": e.mcp("state_task", {"action": "update", "id": stuck, "status": "open"})}
        out["message to a killed session"] = e.mcp("state_tell", {"to": task(held)["assignee"], "text": "there?"})
        noted = 0
        while time.time() - died < 120 and task(held)["status"] == "claimed":
            if noted < 2 and time.time() - died > 20 * (noted + 1):
                noted += 1
                e.mcp("state_task", {"action": "update", "id": held, "note": f"waiting {noted}"})
            time.sleep(0.5)
        out["killed holder, lease 30 s, two notes by others: free after s"] = round(time.time() - died)
        out["blocked task then"] = task(stuck)["status"]
    return out


if __name__ == "__main__":
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("--arm", choices=("state", "none"), required=True)
    a.add_argument("--out", required=True)
    a.add_argument("--part", default="job,chain")
    a.add_argument("--bury", action="store_true", help="job: tell State at once that the killed session is over, as if it had seen the process die")
    a.add_argument("--handover", action="store_true", help="job: --bury, and the next prompt says what State knows of the session before it")
    a.add_argument("--no-task", action="store_true", help="job: State runs, but the job is not a task in it")
    o = a.parse_args()
    W = pathlib.Path(o.out).resolve()
    W.mkdir(parents=True)
    card = {"bin": str(BIN), "arm": o.arm + " bury" * o.bury + " handover" * o.handover + " no-task" * o.no_task}
    parts = o.part.split(",")
    if "probe" in parts:
        card["probe"] = {how: probe(W / f"probe-{how}", how == "ended") for how in ("killed", "ended")}
        card["probe"]["tasks"] = probe_tasks(W / "probe-tasks")
    if "job" in parts or "chain" in parts:
        ledger = Ledger()
        d = Daemon(W / "daemon") if o.arm == "state" else None
        try:
            for part, fn in (("job", job), ("chain", chain)):
                if part in parts:
                    r = card[part] = fn(W, d, ledger, *((o.bury, not o.no_task, o.handover) if part == "job" else ()))
                    r["passed"] = f"{sum(r['checks'].values())}/{len(r['checks'])}"
                    r["usd"] = round(sum(s["usd"] for s in r["sessions"]), 4)
                    r["s"] = round(sum(s["s"] for s in r["sessions"]))
        finally:
            if d:
                d.stop()
    (W / "card.json").write_text(json.dumps(card, indent=1, ensure_ascii=False))
    print(json.dumps(card, ensure_ascii=False))
