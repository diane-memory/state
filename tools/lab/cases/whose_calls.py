"""Several Claude Code sessions in ONE folder: does State credit every state_* call to the session
that made it? Real agents (Haiku), real hooks, real MCP servers.
  STATE_LAB_BIN=... tools/lab/withkeys python3 tools/lab/cases/whose_calls.py --out DIR [--agents 4]
Prints one JSON line: calls credited rightly and wrongly."""
import argparse
import json
import pathlib
import subprocess
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
from labkit import BIN, Claude, Daemon, Ledger, claude_config, run_all

a = argparse.ArgumentParser()
a.add_argument("--out", required=True)
a.add_argument("--agents", type=int, default=4)
o = a.parse_args()
W = pathlib.Path(o.out).resolve()
W.mkdir(parents=True)
repo = W / "shop"
(repo / "src").mkdir(parents=True)
for i in range(o.agents):
    (repo / f"src/part{i}.js").write_text(f"export const part{i} = {i};\n")
subprocess.run("git init -qb main && git add -A && git -c user.name=lab -c user.email=lab@example.invalid commit -qm init", shell=True, cwd=repo, check=True)
ledger = Ledger()
with Daemon(W / "daemon") as d:
    conf = claude_config(W / "conf", d.url)
    ask = """Do these steps one after another, without asking anything:
1. state_intend with text "AG{i} works on part{i}" and resources ["src/part{i}.js"].
2. Read src/part{i}.js, then run `sleep 2`.
3. state_task with action create, title "AG{i} task".
4. Run `sleep 1`. Then state_task with action claim on the task you created.
5. state_decide with title "AG{i} decides", rationale "test".
6. state_remember with title "AG{i} notes", body "AG{i} was here".
Then stop."""
    run_all([Claude(f"ag{i}", repo, ask.replace("{i}", str(i)), conf, ledger, url=d.url, budget=0.04, minutes=4, delay=i * 0.5) for i in range(o.agents)])
    session = {}  # AGi -> its session id, from its own transcript
    for i in range(o.agents):
        for line in open(conf / f"logs/ag{i}.jsonl"):
            if '"session_id"' in line:
                session[f"AG{i}"] = json.loads(line)["session_id"]
                break
    who, right, wrong = {}, 0, []
    tasks = {}
    for _, _, kind, actor, b in d.events():
        if kind == "agent_seen":
            who[b["agent"]] = b["session"]
        text, by = None, None
        if kind == "intention" and b["source"] == "declared":
            text, by = b["text"], b["agent"]
        elif kind == "task_created":
            text, by = b["task"]["title"], b["task"]["created_by"]
            tasks[b["task"]["id"]] = text
        elif kind == "task_changed" and b.get("status") == "claimed":
            text, by = tasks.get(b["id"], ""), b.get("assignee")
        elif kind == "decision_recorded":
            text, by = b["decision"]["title"], b["decision"]["by"]
        elif kind == "memory_stored":
            text, by = b["memory"]["title"], actor
        if text and text.startswith("AG"):
            if who.get(by) == session[text.split()[0]]:
                right += 1
            else:
                wrong.append(f"{kind}: {text!r} credited to {next((k for k, v in session.items() if v == who.get(by)), by)}")
print(json.dumps({"bin": str(BIN), "agents": o.agents, "right": right, "wrong": len(wrong), "examples": wrong[:4]}))
