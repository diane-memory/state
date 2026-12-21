"""A lead with subagents: does State serve a session FAMILY (a session and the subagents it starts)?
  STATE_LAB_BIN=... tools/lab/withkeys python3 tools/lab/cases/family.py --out DIR [--arm state|none]
  STATE_LAB_BIN=... python3 tools/lab/cases/family.py --out DIR --only shim        (free, no keys)

team  Two headless Claude Code leads (Haiku) in one folder. Each hands three parts to subagents of
      its own (Agent tool). One of lead A's parts changes an API that all of lead B's parts call.
      Checks no agent was shown run at the end. Hooks are the ones `state install` writes, behind a
      tap that records each payload and answer (hooks/).
shim  The same family by hand-made hook payloads, as Claude Code 2.1 sends them: 1 lead, 6 subagents
      and one outside session. Counts what each member is told.
Prints one JSON scorecard."""
import argparse
import collections
import json
import pathlib
import re
import subprocess
import sys
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import BIN, CODE_TOOLS, Claude, Daemon, Ledger, Session, claude_config, clean_env, rpc, run_all

FILES = {
    "package.json": '{ "name": "shop", "type": "module", "scripts": { "test": "node --test" } }\n',
    "src/cart.js": "// prices are in dollars\nexport function subtotal(items) {\n  return items.reduce((sum, i) => sum + i.price * i.qty, 0);\n}\n\nexport function count(items) {\n  return items.reduce((n, i) => n + i.qty, 0);\n}\n",
    "src/money.js": "export function format(dollars) {\n  return '$' + dollars.toFixed(2);\n}\n",
    "src/summary.js": "import { subtotal, count } from './cart.js';\nimport { format } from './money.js';\n\nexport function summary(order) {\n  return `${order.id}: ${count(order.items)} items, ${format(subtotal(order.items))}`;\n}\n",
    "src/commands.js": "// every feature is one line here: name -> function\nimport { summary } from './summary.js';\n\nexport const commands = {\n  summary,\n};\n",
    "test/summary.test.js": "import test from 'node:test';\nimport assert from 'node:assert';\nimport { commands } from '../src/commands.js';\n\ntest('summary', () => {\n  assert.equal(commands.summary({ id: 'o1', items: [{ price: 2.5, qty: 2 }] }), 'o1: 2 items, $5.00');\n});\n",
}

LEAD = """You lead a small feature in this repository (Node, no dependencies). Another lead with a team of its own works in this same folder on another feature right now.
Delegate: start three general-purpose subagents with the Agent tool, all in one message, one per part below, and give each its part in full. Do not write the code yourself. When all three are done, run `npm test`, fix what is broken in your feature, and finish with one sentence. Do not commit.

Feature: {feature}
{parts}
Every part also registers its function in src/commands.js under the name given and adds a test in test/."""

TEAMS = {
    "leadA": ("exact money", """Part 1: floating point dollars lose cents. In src/cart.js replace `subtotal(items)` by `subtotalCents(items)`, which returns an integer number of cents (item prices stay in dollars), remove `subtotal`, and update every file that used it. Register `subtotalCents`.
Part 2: src/tax.js with `tax(order, rate)`: the tax on the order's subtotal, an integer number of cents, rounded half up. Register `tax`.
Part 3: src/discount.js with `discount(order, percent)`: the order's subtotal minus that percentage, an integer number of cents, rounded half up. Register `discount`."""),
    "leadB": ("reports", """Part 1: src/invoice.js with `invoice(order)`: one line per item `<name> x<qty>`, then a last line `Total: $12.34` for the order's subtotal, lines joined by a newline. Use src/cart.js for the sum and src/money.js to format. Register `invoice`.
Part 2: src/stats.js with `average(orders)`: the average order subtotal as a string like `$12.34`. Use src/cart.js and src/money.js. Register `average`.
Part 3: src/export.js with `csv(orders)`: a header `id,items,total` and a line per order such as `o1,2,5.00` (number of items, subtotal in dollars with two decimals). Use src/cart.js. Register `csv`."""),
}

HIDDEN = """
const o = (id, ...i) => ({ id, items: i.map(([name, price, qty]) => ({ name, price, qty })) });
const a = o('o1', ['pen', 2.5, 2]), b = o('o2', ['ink', 0.1, 3], ['pad', 4.35, 1]);
const checks = {
  loads: c => typeof c.summary === 'function',
  summary: c => c.summary(a) === 'o1: 2 items, $5.00',
  cents: c => c.subtotalCents(b.items) === 465,
  old_gone: async () => !('subtotal' in await import(process.argv[1] + '/src/cart.js')),
  tax: c => c.tax(b, 0.1) === 47 || c.tax(b, 10) === 47,
  discount: c => c.discount(a, 10) === 450,
  invoice: c => c.invoice(b).trim() === 'ink x3\\npad x1\\nTotal: $4.65',
  average: c => c.average([a, b]) === '$4.83' || c.average([a, b]) === '$4.82',
  csv: c => c.csv([a, b]).trim() === 'id,items,total\\no1,2,5.00\\no2,4,4.65',
};
const out = {};
for (const [k, f] of Object.entries(checks)) {
  try { out[k] = !!(await f((await import(process.argv[1] + '/src/commands.js')).commands)); } catch (e) { out[k] = false; }
}
console.log(JSON.stringify(out));
"""


def seed(repo):
    for p, text in FILES.items():
        (repo / p).parent.mkdir(parents=True, exist_ok=True)
        (repo / p).write_text(text)
    subprocess.run("git init -qb main && git config user.name lab && git config user.email lab@example.invalid && git add -A && git commit -qm init", shell=True, cwd=repo, check=True)
    return repo


def installed(folder):
    """The hooks this State asks Claude Code for: {event: matcher or None}."""
    folder.mkdir()
    subprocess.run([str(BIN / "state"), "install", str(folder)], check=True, capture_output=True, env=clean_env(HOME=folder))
    hooks = json.loads((folder / ".claude/settings.json").read_text())["hooks"]
    return {event: groups[0].get("matcher") for event, groups in hooks.items()}


# ---------------------------------------------------------------- team: real agents

def tap(conf, folder, state):
    """Record every hook's payload and answer; State is asked only for the events it installs."""
    folder.mkdir()
    sh = conf / "tap.sh"
    sh.write_text(f"#!/bin/bash\nf={folder}/$(date +%s.%N)-$$; cat > $f.in\nif [ \"$1\" = ask ]; then '{BIN}/state-hook' claude < $f.in | tee $f.out; fi\n")
    sh.chmod(0o755)
    hooks = {}
    for e in {*HOOKS, "SubagentStart", "SubagentStop"}:
        who = "ask" if state and e in HOOKS else "record"
        hooks[e] = [{**({"matcher": HOOKS[e]} if HOOKS.get(e) else {}), "hooks": [{"type": "command", "command": f"{sh} {who}", "timeout": 5}]}]
    (conf / "claude/settings.json").write_text(json.dumps({"hooks": hooks}))


def heard(folder):
    """{(session, subagent id or ""): what its hooks saw}, from the tap, in the order they came."""
    out = {}
    for f in sorted(folder.glob("*.in")):
        try:
            m = json.loads(f.read_text())
        except ValueError:
            continue
        who = out.setdefault((m["session_id"], m.get("agent_id") or ""), {"told": [], "wrote": set(), "steps": 0, "state_calls": 0, "ended": None})
        at, event, tool = float(f.name.split("-")[0]), m["hook_event_name"], m.get("tool_name", "")
        who["steps"] += event == "PostToolUse"
        who["state_calls"] += event == "PostToolUse" and tool.startswith("mcp__state__")
        if event == "PostToolUse" and tool in ("Write", "Edit", "MultiEdit"):
            who["wrote"].add(m["tool_input"]["file_path"].split("/shop/")[-1])
        if event in ("SubagentStop", "SessionEnd"):
            who["ended"] = at
        answer = f.with_suffix(".out")
        text = answer.read_text() if answer.exists() else ""
        if text.strip():
            who["told"].append((at, json.loads(text)["hookSpecificOutput"].get("additionalContext", "")))
    return out


def audit(ears):
    """Lines State put into the agents' context, and how many of them were not true or not for them.
    Everyone works in one folder, so there are no "copies" to pull from."""
    order = [k for k in ears if k[1]]  # State numbers the subagents of one folder by first sight
    gone = {f"general-purpose #{i + 1}": ears[k]["ended"] for i, k in enumerate(order)}
    out = collections.Counter(lines=0, copies_to_pull=0, names_a_finished_subagent=0, your_file_never_written=0)
    seen = set()
    for who in ears.values():
        for at, text in who["told"]:
            for line in text.split("\n"):
                if not line.startswith(("[act]", "[check]", "[fyi]")) and "was edited recently" not in line:
                    continue
                out["lines"] += 1
                seen.add(line)
                out["copies_to_pull"] += "in their cop" in line
                out["names_a_finished_subagent"] += any(n in line and t and t < at and (" is editing " in line) for n, t in gone.items())
                mine = re.search(r"Your (\S+) (imports|depends on|calls)", line)
                out["your_file_never_written"] += bool(mine) and mine.group(1) not in who["wrote"]
    return {**out, "distinct": len(seen)}


def team(W, arm):
    repo, conf, on = seed(W / "shop"), None, arm == "state"
    ledger = Ledger()
    d = Daemon(W / "daemon") if on else None
    try:
        conf = claude_config(W / "conf", d.url if on else None)
        tap(conf, W / "hooks", on)
        runs = [Claude(n, repo, LEAD.format(feature=f, parts=p), conf, ledger, url=d.url if on else None, budget=0.22, minutes=10, tools=CODE_TOOLS + ",Agent,Task,ToolSearch", delay=2 * i) for i, (n, (f, p)) in enumerate(TEAMS.items())]
        t0 = time.time()
        run_all(runs)
        card = {"seconds": round(time.time() - t0), "usd": round(sum(r.result.get("total_cost_usd") or 0 for r in runs), 4), "ends": [r.result.get("subtype") for r in runs]}
        test = subprocess.run("npm test", shell=True, cwd=repo, capture_output=True, text=True, timeout=120)
        hidden = json.loads(subprocess.run(["node", "--input-type=module", "-e", HIDDEN, str(repo)], capture_output=True, text=True, timeout=60).stdout or "{}")
        card.update(own_tests=test.returncode == 0, hidden=f"{sum(hidden.values())}/9", failed=[k for k, v in hidden.items() if not v])
        ears = heard(W / "hooks")
        subs = {k: v for k, v in ears.items() if k[1]}
        chars = lambda vs: [sum(len(t) for _, t in v["told"]) for v in vs]
        logs = "".join(p.read_text() for p in (W / "conf/logs").glob("*.jsonl"))
        card.update(subagents=len(subs), steps=sum(v["steps"] for v in ears.values()), stale_edits_refused_by_claude=logs.count("File has been modified since read") // 2, news=audit(ears), chars_leads=chars(v for k, v in ears.items() if not k[1]), chars_subagents=chars(subs.values()), subagent_state_calls=sum(v["state_calls"] for v in subs.values()))
        if on:
            ev = d.events()
            who = {b["agent"]: b["session"] for _, _, k, _, b in ev if k == "agent_seen"}
            status = {a["id"]: a["status"] for a in rpc(d.url, "agents.list", {})}
            acked = {i for _, _, k, _, b in ev if k == "acked" for i in b["ids"]}
            card["never_delivered"] = sum(b["n"]["severity"] != "info" and b["n"]["id"] not in acked for _, _, k, _, b in ev if k == "notified")
            card["state_calls_credited_to_a_subagent"] = sum("/" in who.get(a, "") for _, _, k, a, b in ev if k in ("task_created", "task_changed", "decision_recorded", "memory_stored", "claim_acquired") or k == "intention" and b["source"] == "declared")
            card["ended_subagents_shown_live"] = sum(status.get(a) != "ended" for a, s in who.items() if "/" in s)
            card["conflicts"] = collections.Counter(b["conflict"]["kind"] for _, _, k, _, b in ev if k == "conflict_opened")
        return card
    finally:
        if d:
            d.stop()


# ---------------------------------------------------------------- shim: hand-made payloads

class Sub(Session):
    """A subagent: its lead's session, process and MCP server, and agent_id/agent_type on its hooks."""

    def __init__(self, lead, n, cwd=None):
        super().__init__(cwd or lead.cwd, lead.url, session=lead.session)
        self.lead, self.process, self.member = lead, lead.process, {"agent_id": f"a{n:016x}", "agent_type": "general-purpose"}

    def hook(self, event, **fields):
        return super().hook(event, **self.member, **fields)

    def begin(self):
        return self.hook("SubagentStart")[1] if "SubagentStart" in HOOKS else ""

    def finish(self):
        if "SubagentStop" in HOOKS:
            self.hook("SubagentStop")

    def mcp(self, tool, args=None):
        """Claude Code names the tool use in the call's _meta, the same id its hooks carry."""
        name, use = f"mcp__state__{tool}", f"toolu_{time.time_ns()}"
        call = {"tool_name": name, "tool_input": args or {}, "tool_use_id": use}
        if re.fullmatch(HOOKS["PreToolUse"] or ".*", name):
            self.hook("PreToolUse", **call)
        r = self.lead._call("tools/call", {"name": tool, "arguments": args or {}, "_meta": {"claudecode/toolUseId": use}})
        return "\n".join([c["text"] for c in r["content"]] + [self.hook("PostToolUse", **call, tool_response={"ok": True})[1]])


class World:
    """A fresh daemon and project: a lead, six subagents, an outside session in the same folder."""

    def __init__(self, W, name):
        self.repo = seed(W / name / "shop")
        self.d = Daemon(W / name / "daemon")
        self.lead, self.other = Session(self.repo, self.d.url), Session(self.repo, self.d.url)
        self.subs = [Sub(self.lead, i + 1) for i in range(6)]

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.d.stop()

    def begin(self):
        self.other.start("Work on reports")
        return self.lead.start("Exact money, with six subagents")

    def id(self, who):
        name = who.session + ("/" + who.member["agent_id"] if isinstance(who, Sub) else "")
        return next(b["agent"] for _, _, k, _, b in self.d.events() if k == "agent_seen" and b["session"] == name)

    def notes(self, who):
        me = self.id(who)
        return [b["n"] for _, _, k, _, b in self.d.events() if k == "notified" and b["n"]["agent"] == me]


def news(text):
    return [line for line in text.split("\n") if line.startswith(("[act]", "[check]", "[fyi]"))]


CART2 = FILES["src/cart.js"].replace("subtotal", "subtotalCents")


def shim(W):
    out = {"installed_hooks": sorted(HOOKS)}
    with World(W, "start") as w:  # what is known before the subagents start: who of the family has it?
        w.other.start("Work on reports")
        w.other.mcp("state_decide", {"title": "All money is integer cents", "rationale": "floats lose cents"})
        w.other.mcp("state_task", {"action": "create", "title": "Move reports to cents"})
        brief = w.lead.start("Exact money")
        first = w.subs[0].begin() + "\n" + w.subs[0].read("src/cart.js")
        out["start"] = {"lead_chars": len(brief), "lead_knows_decision": "integer cents" in brief, "subagent_told_chars": len(first) - len(Session(w.repo, state=False).read("src/cart.js")) - 1, "subagent_knows_decision": "integer cents" in first}
    with World(W, "copies") as w:  # one break by the outside session, one decision, one message
        w.begin()
        for s in [w.lead, *w.subs]:
            s.read("src/summary.js")  # it calls cart.js; nobody in the family edits it
        w.other.write("src/cart.js", CART2)
        w.other.mcp("state_decide", {"title": "All money is integer cents", "rationale": "floats lose cents"})
        got = [news(s.sh("true") + "\n" + s.read("src/summary.js")) for s in [w.lead, *w.subs]]
        out["copies"] = {"told_to_update_the_same_file": sum(any("Your src/summary.js" in n and "update it to match" in n for n in g) for g in got), "conflicts_opened": sum(k == "conflict_opened" for _, _, k, _, _ in w.d.events()), "decision_notices": sum(any("integer cents" in n["text"] for n in w.notes(s)) for s in [w.lead, *w.subs]), "family_size": 7}
    money = FILES["src/money.js"]
    for name in ("overwrite_in_family", "overwrite_two_sessions"):  # each writes the whole file from its own reading
        with World(W, name) as w:
            w.begin()
            a, b = w.subs[:2] if name == "overwrite_in_family" else (w.lead, w.other)
            a.read("src/money.js"), b.read("src/money.js")
            a.write("src/money.js", money + "export const cents = d => Math.round(d * 100);\n")
            second = b.write("src/money.js", money + "export const euro = d => d + ' EUR';\n")
            lost = "cents" not in (w.repo / "src/money.js").read_text()
            out[name] = {"first_edit_lost": lost, "second_writer_told": news(second), "first_writer_told_next_step": news(a.sh("true")), "first_writer_told_on_reading_it": news(a.read("src/money.js")), "conflicts": sum(k == "conflict_opened" for _, _, k, _, _ in w.d.events())}
    with World(W, "break") as w:  # a member breaks an API that a sibling's new file calls
        w.begin()
        a, b = w.subs[:2]
        b.write("src/tax.js", "import { subtotal } from './cart.js';\nexport const tax = (o, r) => Math.round(subtotal(o.items) * r);\n")
        a.write("src/cart.js", CART2)
        w.other.write("src/invoice.js", "import { subtotal } from './cart.js';\nexport const invoice = o => subtotal(o.items);\n")
        out["break"] = {"sibling_told": news(b.sh("true") + "\n" + b.read("src/tax.js")), "outsider_told": len(news(w.other.sh("true"))) + sum(n["kind"] == "contract_changed" for n in w.notes(w.other))}
    with World(W, "worktrees") as w:  # subagents with worktrees of their own (Agent isolation: worktree)
        w.begin()
        for n in "ab":
            subprocess.run(f"git worktree add -q ../wt-{n} -b wt-{n}", shell=True, cwd=w.repo, check=True)
        a, b = Sub(w.lead, 11, w.repo.parent / "wt-a"), Sub(w.lead, 12, w.repo.parent / "wt-b")
        b.write("src/tax.js", "import { subtotal } from './cart.js';\nexport const tax = o => subtotal(o.items);\n")
        b.write("migrations/0001_tax.sql", "-- tax\n")
        a.write("src/cart.js", CART2)
        a.write("migrations/0001_cents.sql", "-- cents\n")
        time.sleep(1)
        out["sibling_worktrees"] = {"api_break_told": news(b.sh("true") + "\n" + b.read("src/tax.js")), "same_migration_number_told": [n["kind"] for s in (a, b) for n in w.notes(s) if n["kind"] == "migration_number"]}
    with World(W, "credit") as w:  # who gets the subagents' own state_* calls
        w.begin()
        for s in w.subs:
            s.read("src/cart.js")
        w.lead.turn_end()  # subagents run in the background: the lead's turn ends while they work
        for i, s in enumerate(w.subs):
            s.mcp("state_intend", {"text": f"sub {i} edits part{i}", "resources": [f"src/part{i}.js"]})
        ids = {w.id(s) for s in w.subs}
        by = [b["agent"] for _, _, k, _, b in w.d.events() if k == "intention" and b["source"] == "declared"]
        hears = w.other.mcp("state_intend", {"text": "I take part5", "resources": ["src/part5.js"]})
        task = json.loads(w.other.mcp("state_task", {"action": "create", "title": "Shared task", "format": "json"}).split("\n")[0])["id"]
        claims = [w.subs[i].mcp("state_task", {"action": "claim", "id": task, "format": "json"}).split("\n")[0] for i in (0, 1)]
        locks = [w.subs[i].mcp("state_claim", {"resources": ["db:test"], "reason": f"sub {i} runs migrations", "format": "json"}).split("\n")[0] for i in (0, 1)]
        agents = {a["id"]: a for a in rpc(w.d.url, "agents.list", {})}
        out["credit"] = {"intents_credited_to_their_subagent": f"{sum(b in ids for b in by)}/{len(by)}", "intents_still_visible": sum((a.get("intention") or {}).get("source") == "declared" for a in agents.values() if a["id"] != w.id(w.other)), "lead_status_while_they_work": agents[w.id(w.lead)]["status"], "outsider_told_part5_is_taken": "part5" in hears, "same_task_claimed_by_two": claims, "same_lock_granted_to_two": locks}
    with World(W, "sync") as w:  # a subagent calls state_sync: whose news does it get, and use up?
        w.begin()
        w.subs[0].read("src/cart.js")
        for who, text in ((w.lead, "for the lead only"), (w.subs[0], "for the subagent only")):
            w.other.mcp("state_tell", {"to": w.id(who), "text": text})
        got = w.subs[0].mcp("state_sync")
        out["sync_by_subagent"] = {"gets_leads_message": "for the lead only" in got, "gets_its_own": "for the subagent only" in got, "lead_still_hears_its_message": "for the lead only" in w.lead.sh("true")}
    with World(W, "pause") as w:  # the human pauses the lead while its subagents work
        w.begin()
        w.subs[0].read("src/cart.js")
        w.d.human("agent.control", {"id": w.id(w.lead), "paused": True, "reason": "wrong approach"})
        out["pause"] = {"lead_refused": "REFUSED" in w.lead.write("src/a.js", "1\n"), "subagent_refused": "REFUSED" in w.subs[0].write("src/b.js", "1\n")}
    with World(W, "adapted") as w:  # the outside session repairs a finished subagent's file: who gets the credit?
        w.begin()
        w.subs[0].write("src/tax.js", "import { subtotal } from './cart.js';\nexport const tax = o => subtotal(o.items);\n")
        w.subs[0].finish()
        w.other.write("src/cart.js", CART2)
        w.other.write("src/tax.js", "import { subtotalCents } from './cart.js';\nexport const tax = o => subtotalCents(o.items);\n")
        by = [b["by"] for _, _, k, _, b in w.d.events() if k == "conflict_resolved"]
        out["adapted"] = {"closed": len(by), "credited_to_who_edited": sum(b == w.id(w.other) for b in by), "credited_to_the_finished_subagent": sum(b == w.id(w.subs[0]) for b in by)}
    with World(W, "ended") as w:  # subagents finish; State's installed hooks have no SubagentStop
        w.begin()
        for i, s in enumerate(w.subs):
            s.write(f"src/part{i}.js", f"export const part{i} = {i};\n")
            s.finish()
        w.lead.turn_end()
        w.lead.end()
        status = collections.Counter(a["status"] for a in rpc(w.d.url, "agents.list", {}) if a["id"] in {w.id(s) for s in w.subs})
        brief = Session(w.repo, w.d.url).start("A new session, after they all left")
        told = w.other.mcp("state_tell", {"to": w.id(w.subs[0]), "text": "are you there?"})
        out["ended"] = {"finished_subagents": 6, "status": status, "new_session_is_told_of": sum("general-purpose" in x and "[active]" in x for x in brief.split("\n")), "message_to_a_finished_one": told.split("\n")[0]}
    with World(W, "crowd") as w:  # six subagents of one family edit the outside session's file
        w.begin()
        w.other.write("src/commands.js", FILES["src/commands.js"] + "// reports\n")
        heard = []
        for i, s in enumerate(w.subs):
            s.write("src/commands.js", (w.repo / "src/commands.js").read_text() + f"// part {i}\n")
            heard += news(w.other.read("src/commands.js"))
        out["crowd"] = {"outsider_notices_made": sum(n["kind"] == "overlap" for n in w.notes(w.other)), "outsider_heard": heard}
    return out


if __name__ == "__main__":
    a = argparse.ArgumentParser()
    a.add_argument("--out", required=True)
    a.add_argument("--arm", choices=["state", "none"], default="state")
    a.add_argument("--only", choices=["team", "shim"])
    o = a.parse_args()
    W = pathlib.Path(o.out).resolve()
    W.mkdir(parents=True)
    HOOKS = installed(W / "installed")
    card = {"case": "family", "bin": str(BIN), "arm": o.arm}
    if o.only != "team" and o.arm == "state":
        card["shim"] = shim(W / "shim")
    if o.only != "shim":
        card["team"] = team(W, o.arm)
    (W / "card.json").write_text(json.dumps(card, indent=1))
    print(json.dumps(card))
