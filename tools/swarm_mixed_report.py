"""Report for tools/swarm-mixed.sh: cost and turns of each real agent, what State told it, and
what it did about it (State tools it called, edits refused by locks, conflicts it closed)."""
import collections
import json
import sqlite3
import sys

W, REAL = sys.argv[1], int(sys.argv[2])

# the daemon's log: who is who, what each agent was told, what it did
db = sqlite3.connect(f"{W}/data/state.db")
agents = {}  # agent id -> its worktree (r0, r1, ...)
told = collections.defaultdict(list)
blocked = collections.Counter()
resolved = collections.Counter()
for kind, actor, body in db.execute("SELECT kind, actor, body FROM events ORDER BY seq"):
    b = json.loads(body)
    if kind == "agent_seen" and "/real/r" in (b.get("cwd") or ""):
        agents[b["agent"]] = b["cwd"].rsplit("/real/", 1)[1].split("/")[0]
    elif kind == "notified" and b["n"]["kind"] != "withdrawn":
        n = b["n"]
        told[n["agent"]].append((n["severity"], n["kind"], n["text"][:160]))
    elif kind == "claim_blocked":
        blocked[b["agent"]] += 1
    elif kind == "conflict_resolved":
        resolved[actor] += 1

print(f"\n{'agent':<6} {'cost $':>8} {'turns':>6} {'in tok':>9} {'cache rd':>10} {'out tok':>8} {'told':>5} {'act':>4} {'state tools':<44} result")
total = 0.0
for i in range(REAL):
    cost = turns = inp = cache = out = 0
    tools = collections.Counter()
    result = ""
    try:
        for line in open(f"{W}/logs/real{i}.jsonl"):
            try:
                m = json.loads(line)
            except ValueError:
                continue
            if m.get("type") == "assistant":
                for c in m.get("message", {}).get("content", []):
                    if c.get("type") == "tool_use" and c.get("name", "").startswith("mcp__state__"):
                        tools[c["name"].replace("mcp__state__", "")] += 1
            if m.get("type") == "result":
                cost = m.get("total_cost_usd") or 0
                turns = m.get("num_turns") or 0
                u = m.get("usage") or {}
                inp, cache, out = u.get("input_tokens", 0), u.get("cache_read_input_tokens", 0), u.get("output_tokens", 0)
                result = (m.get("subtype") or "") + ": " + (m.get("result") or "").replace("\n", " ")[:70]
    except FileNotFoundError:
        result = "no log"
    total += cost
    aid = next((a for a, w in agents.items() if w == f"r{i}"), None)
    t = told.get(aid, [])
    act = sum(1 for s, _, _ in t if s == "high")
    used = ", ".join(f"{k}×{v}" for k, v in tools.most_common()) or "-"
    print(f"r{i:<5} {cost:>8.3f} {turns:>6} {inp:>9} {cache:>10} {out:>8} {len(t):>5} {act:>4} {used[:44]:<44} {result}")
print(f"\ntotal cost of the real agents: ${total:.2f}")

# how much of each real agent's context State put there: hook context (briefing, news) and the
# answers of State's tools, against everything the model was given fresh (input + cache writes)
import glob
print(f"\n{'agent':<6} {'state chars':>11} {'hook ctx':>9} {'tools':>7} {'fresh tok':>10} {'state %':>8}  largest hook context")
for i in range(REAL):
    files = glob.glob(f"{W}/claude/projects/*-real-r{i}/*.jsonl")
    hook = tool = 0
    largest = (0, "")
    ids = set()
    seen = set()
    for f in files:
        for line in open(f):
            try:
                m = json.loads(line)
            except ValueError:
                continue
            a = m.get("attachment") or {}
            if a.get("type") == "hook_additional_context" and m.get("uuid") not in seen:
                seen.add(m.get("uuid"))
                n = len(str(a.get("content", "")))
                hook += n
                if "persisted-output" in str(a.get("content", "")):
                    largest = max(largest, (n, f"{a.get('hookEvent')} OVER THE LIMIT (moved to a file)"))
                else:
                    largest = max(largest, (n, a.get("hookEvent", "")))
            msg = m.get("message") or {}
            if m.get("type") == "assistant":
                for c in msg.get("content", []) if isinstance(msg.get("content"), list) else []:
                    if c.get("type") == "tool_use" and c.get("name", "").startswith("mcp__state__"):
                        ids.add(c["id"])
            if m.get("type") == "user":
                for c in msg.get("content", []) if isinstance(msg.get("content"), list) else []:
                    if c.get("type") == "tool_result" and c.get("tool_use_id") in ids:
                        ids.discard(c["tool_use_id"])  # a transcript can repeat a message
                        tool += len(json.dumps(c.get("content")))
    fresh = 0
    try:
        for line in open(f"{W}/logs/real{i}.jsonl"):
            m = json.loads(line) if line.startswith("{") else {}
            if m.get("type") == "result":
                u = m.get("usage") or {}
                fresh = u.get("input_tokens", 0) + u.get("cache_creation_input_tokens", 0)
    except FileNotFoundError:
        pass
    pct = 100 * (hook + tool) / 4 / fresh if fresh else 0
    print(f"r{i:<5} {hook + tool:>11} {hook:>9} {tool:>7} {fresh:>10} {pct:>7.1f}%  {largest[1]} {largest[0]}")

print("\nwhat State told the real agents (by kind):")
kinds = collections.Counter(k for a in agents for _, k, _ in told.get(a, []))
print("  " + ", ".join(f"{k} {v}" for k, v in kinds.most_common()))
for a, w in sorted(agents.items(), key=lambda x: x[1]):
    for s, k, text in told.get(a, [])[:4]:
        print(f"  {w} [{s}] {text}")
print("\nedits refused by locks, per real agent:", {agents[a]: c for a, c in blocked.items() if a in agents})
try:
    sim = json.load(open(f"{W}/sim.json"))
    print(f"\nsimulated agents: {sim['agents']}, {sim['calls']} calls, failed open {sim['failed_open']}, per agent-hour {sim['per_agent_hour']['lines']:.0f} lines / {sim['per_agent_hour']['chars'] / 4:.0f} tokens")
except Exception as e:  # noqa: BLE001
    print("no simulated report:", e)
