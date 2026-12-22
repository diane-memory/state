"""One agent, one small job, nobody else in the repository: what does State cost it, and does the job
come out the same? The jobs are four of the features of branches.py, with their hidden checks.

  STATE_LAB_BIN=... tools/lab/withkeys python3 tools/lab/cases/alone.py --arm state|none --out DIR
      [--only invoice,report] [--rounds 3] [--budget 0.03]
      [--second 20]    another session starts in a second worktree so many seconds after the first:
                       is the first told, and what does it do then?

Prints one JSON scorecard (also in DIR/score.json). `first_tokens` is the size of the first request,
`only_for_state` counts requests in which the agent called State's tools and nothing else."""
import argparse
import json
import pathlib
import statistics
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from branches import TASKS, checks, git, own_tests, seed
from labkit import BIN, Claude, Daemon, Ledger, claude_config, run_all

PROMPT = "{task}\n\nWhen `python3 -m unittest` passes, commit your work and stop. Nobody can answer questions."


def spent(log):
    """What the transcript of a run says it took."""
    first, requests, calls, only, told = None, set(), [], 0, []
    by_request = {}
    for line in open(log):
        try:
            m = json.loads(line)
        except ValueError:
            continue
        if m.get("type") == "assistant":
            i, u = m["message"]["id"], m["message"].get("usage", {})
            requests.add(i)
            if first is None:
                first = sum(u.get(k, 0) for k in ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"))
            by_request.setdefault(i, []).extend(c["name"] for c in m["message"]["content"] if c.get("type") == "tool_use")
        elif "here too now" in line:
            told.append(len(requests))
    for names in by_request.values():
        states = [n for n in names if "state" in n or n == "ToolSearch"]
        calls += states
        only += bool(names) and len(states) == len(names)
    return {"first_tokens": first, "requests": len(requests), "state_calls": calls, "only_for_state": only, "told_of_the_other_at_request": told[:1]}


def one(folder, name, o, ledger):
    repo = folder / "repo"
    repo.mkdir(parents=True)
    seed(repo)
    d = Daemon(folder / "daemon") if o.arm == "state" else None
    try:
        url = d and d.url
        conf = claude_config(folder / "conf", url)
        agents = [Claude(name, repo, PROMPT.format(task=TASKS[name]), conf, ledger, url=url, budget=o.budget, minutes=8)]
        places = {name: repo}
        if o.second:
            other = "report" if name != "report" else "export"
            git(repo, "worktree", "add", "-qb", other, str(folder / other))
            places[other] = folder / other
            agents.append(Claude(other, folder / other, PROMPT.format(task=TASKS[other]), conf, ledger, url=url, budget=o.budget, minutes=8, delay=o.second))
        run_all(agents)
        left = {} if not d else {k: sum(1 for _, _, kind, _, _ in d.events() if kind == k) for k in ("decision_recorded", "memory_stored")}
    finally:
        if d:
            d.stop()
    return [{"job": a.name, "cost": round(a.result.get("total_cost_usd", 0), 5), "output_tokens": a.result.get("usage", {}).get("output_tokens"), "end": a.result.get("subtype"),
             "hidden": sum(checks(places[a.name], a.name)), "own_tests": own_tests(places[a.name]), **spent(a.out), "left": left} for a in agents]


def main():
    a = argparse.ArgumentParser()
    a.add_argument("--arm", choices=["state", "none"], default="state")
    a.add_argument("--out", required=True)
    a.add_argument("--only", default="invoice,report,export,dashboard")
    a.add_argument("--rounds", type=int, default=1)
    a.add_argument("--budget", type=float, default=0.03)
    a.add_argument("--second", type=float, default=0)
    o = a.parse_args()
    W, ledger = pathlib.Path(o.out).resolve(), Ledger()
    runs = [r for i in range(o.rounds) for n in o.only.split(",") for r in one(W / f"{n}-{i}", n, o, ledger)]
    mean = lambda k: round(statistics.mean(r[k] or 0 for r in runs), 5)
    score = {"case": "alone", "arm": o.arm, "bin": str(BIN) if o.arm == "state" else None, "runs": runs, "hidden": f"{sum(r['hidden'] for r in runs)} of {4 * len(runs)}",
             "mean": {k: mean(k) for k in ("cost", "first_tokens", "requests", "output_tokens", "only_for_state")}, "state_calls": sum(len(r["state_calls"]) for r in runs)}
    (W / "score.json").write_text(json.dumps(score, indent=1))
    print(json.dumps(score))


if __name__ == "__main__":
    main()
