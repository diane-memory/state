"""A team without code: Gemini agents study one black box with a shared, limited supply of noisy
experiments, and each reports the best recipe and the hidden rules it believes in. Sharing pays:
no agent can afford the study alone.
  STATE_LAB_BIN=... tools/lab/withkeys python3 tools/lab/cases/research.py --arm state --out DIR
Arms: state (the state_* tools), none (a shared notes file instead), solo (no sharing at all).
Prints one JSON line. The hidden rules are never shown to the agents. An agent that left no report
scores 0: look at "reports" before comparing scores."""
import argparse
import collections
import itertools
import json
import pathlib
import random
import subprocess
import sys
import threading
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import BIN, Daemon, Gemini, Ledger, Session, run_all, told

a = argparse.ArgumentParser()
a.add_argument("--arm", choices=["state", "none", "solo"], required=True)
a.add_argument("--out", required=True)
a.add_argument("--agents", type=int, default=6)
a.add_argument("--pool", type=int, default=60, help="experiments for the whole team")
a.add_argument("--each", type=int, default=12, help="the most one agent may run")
a.add_argument("--budget", type=float, default=0.20, help="dollars per agent; give both arms the same, and enough that all of them report")
a.add_argument("--hooks", action="store_true", help="agents with State's hooks, as Claude Code has")
o = a.parse_args()

# ---- the black box: single effects, and pairs of levels that only matter together
MAIN = {
    "temperature": {"30C": 0, "50C": 6, "70C": 3, "90C": -6},
    "acidity": {"pH5": 0, "pH7": 4, "pH9": 0},
    "solvent": {"water": 0, "ethanol": 4, "acetone": 2},
    "catalyst": {"no_catalyst": -4, "iron": 8, "nickel": 3, "zinc": 0},
    "stirring": {"slow": 0, "fast": 0},
    "light": {"dark": 0, "uv": 3},
    "additive": {"no_additive": 0, "salt": 3, "urea": 0},
    "time": {"1h": 0, "4h": 4, "12h": 5},
    "pressure": {"1bar": 0, "5bar": 0},
}
RULES = {  # hidden
    ("zinc", "uv"): 20, ("iron", "uv"): -15, ("urea", "pH9"): 18, ("nickel", "acetone"): 16,
    ("90C", "acetone"): -20, ("zinc", "salt"): -14, ("fast", "5bar"): 12,
}
FACTOR = {level: f for f, levels in MAIN.items() for level in levels}
HIDDEN = {frozenset(k): v for k, v in RULES.items()}


def true_yield(c):
    on = set(c.values())
    return 40 + sum(MAIN[f][c[f]] for f in MAIN) + sum(v for k, v in RULES.items() if on >= set(k))


ALL = [true_yield(dict(zip(MAIN, x))) for x in itertools.product(*MAIN.values())]
MEAN, BEST = sum(ALL) / len(ALL), max(ALL)

CONFIG = {"type": "object", "properties": {f: {"type": "string", "enum": list(v)} for f, v in MAIN.items()}, "required": list(MAIN)}
level = {"type": "string", "enum": list(FACTOR)}
RULE = {"type": "object", "properties": {"level_a": level, "level_b": level, "effect": {"type": "string", "enum": ["raises", "lowers"]}}, "required": ["level_a", "level_b", "effect"]}


class Lab:
    """The experiments, the notes file and the reports of one run."""

    def __init__(self):
        self.lock, self.runs, self.reports, self.notes, self.read = threading.Lock(), [], {}, [], collections.defaultdict(int)

    def experiment(self, me, args):
        out = []
        with self.lock:
            for c in (args.get("configs") or [])[:4]:
                if any(c.get(f) not in MAIN[f] for f in MAIN):
                    out.append(f"refused: give every factor one of its levels ({c})")
                elif len(self.runs) >= o.pool or sum(r[0] == me for r in self.runs) >= o.each:
                    out.append("refused: no experiments left for you")
                else:
                    key = tuple(c[f] for f in MAIN)
                    nth = sum(r[1] == key for r in self.runs)
                    y = round(true_yield(c) + random.Random(f"{key}{nth}").gauss(0, 2), 1)
                    self.runs.append((me, key, y))
                    out.append(f"experiment {len(self.runs)}: {' '.join(key)} -> yield {y}")
            mine = sum(r[0] == me for r in self.runs)
            return "\n".join(out) + f"\nYou have run {mine} of at most {o.each}; the team has {o.pool - len(self.runs)} of {o.pool} left."

    def submit(self, me, args):
        if me in self.reports:
            return "You have already reported. Stop now."
        self.reports[me] = args
        return "Report recorded. You are done: stop now."

    def append(self, me, args):
        with self.lock:
            self.notes.append((me, args.get("text", "")))
        return "added"

    def show(self, me, args):
        with self.lock:
            self.read[me] = len(self.notes)
            return "\n".join(f"[{who}] {text}" for who, text in self.notes) or "(empty)"

    def tools(self, me, session):
        def tool(text, props, fn, required=()):
            return {"description": text, "parameters": {"type": "object", "properties": props, "required": list(required)}}, fn

        def experiment(args):
            text = self.experiment(me, args)
            if o.hooks:  # an MCP tool of another server, as the agent's hooks see it
                text += "\n" + session().hook("PostToolUse", tool_name="mcp__lab__experiment", tool_input=args, tool_response={"ok": True})[1]
            return text

        t = {
            "experiment": tool("Run up to 4 experiments. Each costs one from the team's supply.", {"configs": {"type": "array", "items": CONFIG}}, experiment, ["configs"]),
            "wait": tool("Wait some seconds (at most 45) for your teammates.", {"seconds": {"type": "integer"}}, lambda x: time.sleep(max(0, min(45, int(x.get("seconds") or 20)))) or "waited"),
            "submit_report": tool("Your final report, once.", {"best": CONFIG, "rules": {"type": "array", "items": RULE, "description": "the pair interactions you believe in"}}, lambda x: self.submit(me, x), ["best", "rules"]),
        }
        if o.arm == "none":
            t["append_notes"] = tool("Add a note to the team's shared notes file.", {"text": {"type": "string"}}, lambda x: self.append(me, x), ["text"])
            t["read_notes"] = tool("Read the team's shared notes file.", {}, lambda x: self.show(me, x))
        return t


TASK = """You are {me}, one of {n} scientists who study the same chemical process at the same time. Find the recipe with the highest yield, and the hidden rules of the process.

The factors and their levels:
{factors}

What is known: the yield is a base value, plus a small effect of each single level (up to about 8), plus the effects of 5 to 8 hidden pair rules. A pair rule adds or removes 10 to 20 when two particular levels of two different factors are used together. Measurements have random noise (standard deviation 2).

The team has {pool} experiments in total and you may run at most {each} of them: far too few for one person to find all the rules, so what the team learns together decides the result.{share}

When the experiments are used up, or nothing more can be learned, call submit_report with the best recipe and every pair rule you believe in, from your own experiments and from your teammates'. A wrong rule costs as much as a right one earns. Everybody reports for themselves, and the team's score is the average, so it matters that everybody knows what the team knows. Work on your own until your report is in; nobody will answer questions. You have about 20 steps in all; several tools may be called in one step."""
SHARE = {
    "state": " Your teammates work in the same project; the team shares its state through the state_* tools. ",
    "none": " The team shares a notes file: append_notes and read_notes.",
    "solo": " You cannot reach your teammates.",
}


def rules_of(report):
    """{pair: +1/-1} as reported, without pairs inside one factor."""
    out = {}
    for r in report.get("rules") or []:
        x, y = r.get("level_a"), r.get("level_b")
        if x in FACTOR and y in FACTOR and FACTOR[x] != FACTOR[y]:
            out[frozenset((x, y))] = 1 if r.get("effect") == "raises" else -1
    return out


def right(rules):
    return {k for k, v in rules.items() if HIDDEN.get(k, 0) * v > 0}


W = pathlib.Path(o.out).resolve()
W.mkdir(parents=True)
project = W / "process-study"
project.mkdir()
(project / "README.md").write_text("# Process study\n\nNotes of the team that studies the process. There is no code here.\n")
subprocess.run("git init -qb main && git add -A && git -c user.name=lab -c user.email=lab@example.invalid commit -qm init", shell=True, cwd=project, check=True)
lab, ledger = Lab(), Ledger()
daemon = Daemon(W / "daemon") if o.arm == "state" else None
share = SHARE[o.arm]
if daemon:  # a real MCP client shows its model the server's own instructions
    s = Session(project, daemon.url, kind="probe", hooks=False)
    s.tools()
    share += "What its server says of itself: " + s._send("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "0"}})["instructions"]
    s.end()

team, saw = [], collections.defaultdict(list)
for i in range(o.agents):
    me = f"scientist-{i + 1}"
    prompt = TASK.format(me=me, n=o.agents, pool=o.pool, each=o.each, share=share, factors="\n".join(f"- {f}: {', '.join(v)}" for f, v in MAIN.items()))
    g = Gemini(me, project, prompt, W, ledger, url=daemon and daemon.url, budget=o.budget, turns=45, minutes=14, hooks=o.hooks, kind="claude" if o.hooks else "gemini", local_tools=False, extra_tools=lab.tools(me, lambda i=i: team[i].s), delay=i * 0.5)
    call = g.s.mcp

    def mcp(tool, args=None, me=me, call=call):
        text = call(tool, args)
        saw[me].append((tool, args or {}, text, me in lab.reports))
        return text
    g.s.mcp = mcp

    def do(name, args, g=g, do=g.do):  # an agent cut off by its budget would leave no report
        return do(name, args) + ("\n[lab] Time is nearly up: call submit_report in your next step." if g.cost > 0.65 * g.budget and g.name not in lab.reports else "")
    g.do = do
    team.append(g)
run_all(team)

# ---- the score
ran, known = collections.Counter(k for _, k, _ in lab.runs), collections.defaultdict(set)
for me, key, _ in lab.runs:
    known[me] |= {frozenset(p) for p in itertools.combinations(key, 2)}
rows, believed = [], {}
for g in team:
    r = lab.reports.get(g.name, {})
    rules = believed[g.name] = rules_of(r)
    ok = right(rules)
    best = r.get("best") or {}
    y = true_yield(best) if all(best.get(f) in MAIN[f] for f in MAIN) else MEAN
    f1 = 2 * len(ok) / (len(rules) + len(RULES)) if rules else 0
    part = max(0, (y - MEAN) / (BEST - MEAN))
    rows.append({"agent": g.name, "score": round(50 * part + 50 * f1, 1), "yield": y, "rules_right": len(ok), "rules_wrong": len(rules) - len(ok), "right_but_never_tried_by_itself": len(ok - known[g.name]),
                 "experiments": sum(m == g.name for m, _, _ in lab.runs), "usd": round(g.cost, 3), "calls": g.calls, "stopped": g.stopped})
avg = lambda k: round(sum(r[k] for r in rows) / len(rows), 2)
votes = collections.Counter((k, v) for r in believed.values() for k, v in r.items())
card = {
    "arm": o.arm + ("+hooks" if o.hooks else ""), "bin": str(BIN) if daemon else None, "score": avg("score"), "score_of_those_who_reported": round(sum(r["score"] for r in rows if r["agent"] in lab.reports) / max(1, len(lab.reports)), 1), "true_yield": avg("yield"), "best_possible": BEST,
    "rules_right": avg("rules_right"), "rules_wrong": avg("rules_wrong"), "rules_hidden": len(RULES), "found_by_anyone": len(set().union(*(right(r) for r in believed.values()))),
    "from_others": avg("right_but_never_tried_by_itself"), "best_measured": max((true_yield(dict(zip(MAIN, k))) for k in ran), default=None),
    "contradictions": sum(1 for k, v in votes if v > 0 and (k, -1) in votes), "different_best_recipes": len({json.dumps(r.get("best"), sort_keys=True) for r in lab.reports.values()}),
    "experiments": len(lab.runs), "repeated": len(lab.runs) - len(ran), "reports": len(lab.reports), "usd": round(sum(g.cost for g in team), 3), "tokens_in": sum(g.usage["in"] for g in team), "tokens_out": sum(g.usage["out"] for g in team), "agents": rows,
}
if o.arm == "none":
    card["notes"] = {"written": len(lab.notes), "read_by_each_at_the_end": [lab.read[g.name] for g in team]}
if daemon:
    shared = []  # (kind, author, title, body) of everything an agent wrote for the others
    for _, _, kind, actor, b in daemon.events():
        if kind == "memory_stored":
            shared.append(("note", actor, b["memory"]["title"], b["memory"]["body"]))
        elif kind == "decision_recorded":
            shared.append(("decision", actor, b["decision"]["title"], b["decision"]["rationale"]))
        elif kind == "note" and b.get("from"):
            shared.append(("message", actor, b["text"], ""))
        elif kind == "intention" and b.get("source") == "declared":
            shared.append(("intention", actor, b["text"], ""))
    sent = collections.Counter(t for calls in saw.values() for t, *_ in calls)
    reach = collections.defaultdict(list)  # how many teammates had an item on their screen before they reported
    for kind, _, title, _ in shared:
        writer = [m for m, calls in saw.items() if any(title[:60] in json.dumps(x, ensure_ascii=False) for _, x, _, _ in calls)]
        reach[kind].append(sum(any(title[:60] in out or title[:60] in out.replace('\\"', '"') for _, _, out, late in calls if not late) for m, calls in saw.items() if m not in writer[:1]))
    dropped = sum(1 for calls in saw.values() for t, _, out, _ in calls if t in ("state_remember", "state_decide") and ('"merged":true' in out or '"duplicate":true' in out))
    card["state"] = {"calls": dict(sent), "written": dict(collections.Counter(k for k, *_ in shared)), "bodies_sent": sum(1 for c in saw.values() for t, x, _, _ in c if t == "state_remember" and x.get("body")), "bodies_kept": sum(1 for k, _, _, b in shared if k == "note" and b),
                     "taken_for_duplicates": dropped, "teammates_reached": {k: round(sum(v) / len(v), 1) for k, v in reach.items()}, "news": dict(collections.Counter(k for n in told(daemon)[1].values() for _, k, _ in n))}
    (W / "saw.json").write_text(json.dumps(saw, ensure_ascii=False, indent=1))
    daemon.stop()
(W / "lab.json").write_text(json.dumps({"runs": lab.runs, "reports": lab.reports, "notes": lab.notes}, ensure_ascii=False, indent=1))
(W / "card.json").write_text(json.dumps(card, ensure_ascii=False, indent=1))
print(json.dumps(card, ensure_ascii=False))
