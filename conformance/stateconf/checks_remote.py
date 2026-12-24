"""Remote MCP and the edge protocol (cloud): protocol.md §8, §10."""
import json

from .core import Admin, check, expect, http


def mcp(srv, token, body, kind="codex"):
    return http("POST", srv.url + "/mcp", body, {"Authorization": f"Bearer {token}", "X-State-Kind": kind})


@check("MCP-1", "MCP-2", "MCP-4", profiles=("cloud",))
def remote_mcp_handshake(srv):
    t, name = srv.token("mcp", "agent")
    r = mcp(srv, t, {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "conformance", "version": "0.1"}}})
    res = (r.json or {}).get("result") or {}
    expect(r.status == 200 and res.get("protocolVersion") and "tools" in (res.get("capabilities") or {}) and res.get("serverInfo"), f"initialize: {r!r}")
    r = mcp(srv, t, {"jsonrpc": "2.0", "method": "notifications/initialized"})
    expect(r.status == 202 and not r.raw, f"a notification got a body: {r!r}")
    r = mcp(srv, t, {"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
    tools = {x["name"]: x for x in ((r.json or {}).get("result") or {}).get("tools", [])}
    agent_tools = ["state_sync", "state_overview", "state_report", "state_tell", "state_intend", "state_claim", "state_release", "state_task", "state_decide", "state_remember", "state_recall", "state_deps", "state_link", "state_resolve"]
    missing = [x for x in agent_tools if x not in tools]
    expect(not missing, f"tools/list lacks {missing}")
    expect(all(isinstance(tools[x].get("inputSchema"), dict) and tools[x]["inputSchema"].get("type") == "object" for x in agent_tools), "a tool without an object inputSchema")
    r = mcp(srv, t, {"jsonrpc": "2.0", "id": 3, "method": "no/such"})
    expect((r.json or {}).get("error", {}).get("code") == -32601, f"an unknown method: {r!r}")


@check("MCP-3", "MCP-5", profiles=("cloud",))
def remote_mcp_tools_call_methods(srv):
    t, name = srv.token("mcp", "agent")
    res = srv.uniq("db:mcp")
    before = srv.version()
    r = mcp(srv, t, {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "state_claim", "arguments": {"resources": [res]}}})
    expect(r.status == 200 and "result" in (r.json or {}), f"tools/call: {r!r}")
    acq = [e["body"]["claim"] for e in srv.events_since(before) if e["body"]["type"] == "claim_acquired"]
    expect(acq and acq[0]["resource"] == res, f"state_claim did not claim: {acq}")
    seen = [e["body"] for e in srv.events_since(before) if e["body"]["type"] == "agent_seen"]
    who = acq[0]["agent"]
    ag = srv.snapshot()["state"]["agents"].get(who)
    expect(ag and ag["kind"] == "codex" and ag["session"] == f"remote:{name}", f"the remote MCP agent: {ag} {seen}")
    r = mcp(srv, t, {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "state_freeze", "arguments": {"resources": [res]}}})
    body = json.dumps(r.json)
    expect(r.status in (200, 403) and ("error" in (r.json or {}) or "isError" in body or "operator" in body), f"an operator tool from an agent token: {r!r}")
    expect(not [c for c in srv.snapshot()["state"]["claims"].values() if c["resource"] == res and c["agent"].startswith("human")], "an agent token froze a resource")


@check("MCP-6", profiles=("cloud",))
def agents_are_told_decisions_are_the_humans(srv):
    t, _ = srv.token("mcp", "agent")
    d = srv.ok("decision.record", {"title": srv.uniq("Keep the old API")}, srv.agent())["id"]
    before = srv.version()
    r = mcp(srv, t, {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "state_resolve", "arguments": {"id": d}}})
    res = (r.json or {}).get("result") or {}
    text = " ".join(c.get("text", "") for c in res.get("content", []))
    expect(r.status == 200 and res.get("isError") is True and "state_tell" in text, f"state_resolve on a decision: {r!r}")
    expect(not [e for e in srv.events_since(before) if e["body"]["type"] == "decision_status"], "an agent changed a decision")
    expect(srv.snapshot()["state"]["decisions"][d]["status"] == "active", "the decision changed")


@check("MCP-7", "MCP-8", profiles=("cloud",))
def remote_mcp_takes_only_its_tools_and_their_parameters(srv):
    t, _ = srv.token("mcp", "agent")
    other = srv.agent()

    def tool(name, args):
        r = mcp(srv, t, {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})
        res = (r.json or {}).get("result") or {}
        return " ".join(c.get("text", "") for c in res.get("content", [])), res.get("isError"), r

    before = srv.version()
    text, error, r = tool("conflict.open", {"title": srv.uniq("fake")})
    expect(error is True and "state_sync" in text, f"an RPC method name as a tool: {r!r}")
    expect(not [e for e in srv.events_since(before) if e["body"]["type"] == "conflict_opened"], "a method name ran as a tool")
    text, error, r = tool("state_claim", {"colour": "red"})
    expect(error is True and "resources" in text and "colour" in text, f"a claim of nothing: {r!r}")
    res = srv.uniq("db:whose")
    text, error, r = tool("state_claim", {"resources": [res], "agent": other.id, "by": "human"})
    expect(not error and "agent" in text, f"an argument that is no parameter is not named: {r!r}")
    held = [c["agent"] for c in srv.snapshot()["state"]["claims"].values() if c["resource"] == res]
    expect(held and other.id not in held and "human" not in held, f"the claim went to {held}")
    title = srv.uniq("Parser")
    task = srv.ok("task.create", {"title": title}, other)["id"]
    tool("state_task", {"action": "claim", "id": task, "note": "first the lexer"})
    tool("state_task", {"action": "update", "id": task, "text": "lexer done", "status": ""})
    t1 = srv.ok("task.get", {"id": task}, other)
    expect(t1["title"] == title and [n["text"] for n in t1.get("notes", [])] == ["first the lexer", "lexer done"], f"words about a task are notes on it: {t1}")
    tool("state_task", {"action": "release", "id": task, "status": "", "note": ""})
    expect(srv.ok("task.get", {"id": task}, other)["status"] == "open", "an empty status kept a task from being given back")


@check("MCP-9", profiles=("cloud",))
def remote_mcp_answers_in_words(srv):
    t, _ = srv.token("mcp", "agent")

    def text(name, args):
        r = mcp(srv, t, {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}})
        return ((r.json or {}).get("result") or {}).get("content", [{}])[0].get("text", "")

    title = srv.uniq("Add retries")
    calls = [("state_task", {"action": "create", "title": title}), ("state_claim", {"resources": [srv.uniq("db:words")]}), ("state_recall", {"query": title}), ("state_deps", {"resource": "src/none.ts"}), ("state_release", {})]
    for name, args in calls:
        got = text(name, args)
        expect(got and not got.lstrip().startswith(("{", "[{")) and '":' not in got, f"{name} answers JSON: {got[:300]}")
    raw = text("state_claim", {"resources": [srv.uniq("db:raw")], "format": "json"})
    expect(json.loads(raw).get("granted") is True, f"format json: {raw[:300]}")


def push(srv, token, batches):
    return http("POST", srv.url + "/v1/edge/push", {"batches": batches}, {"Authorization": f"Bearer {token}"})


def seen(edge, agent, session, cwd=None):
    return {"type": "agent_seen", "agent": agent, "kind": "codex", "name": f"codex · {edge}", "session": session, "cwd": cwd or f"{edge}:/home/dev/app"}


def an_edge_with_a_repository(srv):
    """An agent on an edge, in a worktree of a new repository: (the repository, the folder's name)."""
    t, edge = srv.token("laptop", "agent")
    me, name = srv.uniq("codex-edge"), srv.uniq("shop")
    repo, path = f"{name}~1a2b3c", f"{edge}:/home/dev/{name}"
    tree = {"path": path, "repo": repo, "name": name, "branch": "x", "head": "1" * 40, "subject": "", "dirty": [], "updated": 1, "base": "main", "ahead": 1}
    r = push(srv, t, [{"seq": 1, "actor": me, "bodies": [{**seen(edge, me, srv.uniq("s"), cwd=path), "repo": repo, "worktree": path, "branch": "x"}, {"type": "worktree_state", "wt": tree}]}])
    expect(r.ok and r.result["refused"] == 0, f"push: {r!r}")
    return repo, name


@check("MCP-10", profiles=("cloud",))
def a_remote_agent_works_where_its_files_are(srv):
    t, name = srv.token("mcp", "agent")
    for _ in range(2):
        repo, _folder = an_edge_with_a_repository(srv)
        r = mcp(srv, t, {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "state_intend", "arguments": {"text": "round the prices", "resources": [f"file:{repo}/price.ts"], "format": "json"}}})
        said = json.loads(r.json["result"]["content"][0]["text"])
        expect(said.get("alone") is False, f"it is alone beside the edge's agent: {said}")
        me = [a for a in srv.snapshot()["state"]["agents"].values() if a["session"] == f"remote:{name}"]
        expect(len(me) == 1 and me[0]["repo"] == repo, f"where it works: {me}")


@check("HOOK-20", profiles=("cloud",))
def hooks_without_an_edge_are_not_told_apart_by_the_folders_name(srv):
    repo, name = an_edge_with_a_repository(srv)
    t, _ = srv.token("runner", "agent")
    srv.ok("lock.freeze", {"resources": [f"file:{repo}/src/price.ts"], "reason": "conformance"}, Admin(srv))

    session, folder = srv.uniq("s"), f"/runner/another/{name}"

    def hook(event, **more):
        return str(srv.hook("claude", {"hook_event_name": event, "session_id": session, "cwd": folder, **more}, t).raw)

    expect("frozen" in hook("SessionStart"), "the session is not told that no freeze binds it")
    said = hook("PreToolUse", tool_name="Write", tool_input={"file_path": f"{folder}/src/price.ts"})
    expect('"deny"' not in said, f"a folder was taken for the repository of its name: {said}")


@check("EDGE-1", "EDGE-2", "EDGE-3", "ID-7", profiles=("cloud",))
def an_edge_speaks_only_for_its_machine(srv):
    t, edge = srv.token("laptop", "agent")
    other = srv.agent()  # lives elsewhere
    me = srv.uniq("codex-edge")
    before = srv.version()
    r = push(srv, t, [{"seq": 1, "actor": me, "bodies": [
        seen(edge, me, srv.uniq("s")),
        {"type": "intention", "agent": me, "text": "fix the build", "source": "declared"},
        {"type": "claim_acquired", "claim": {"id": "c1", "agent": me, "resource": srv.uniq("db:x"), "mode": "exclusive", "reason": "", "created": 0, "expires": 1, "lease_ms": 1, "waiters": {}}},
        seen(edge, srv.uniq("codex-away"), srv.uniq("s"), cwd="/home/someone/else"),
        seen(edge, other.id, other.session),
        seen(edge, "human", srv.uniq("s")),
        seen(edge, "\u200bhuman", srv.uniq("s")),
        # "<edge>:beside:/…" is on the machine "<edge>:beside" (ID-7), not under "<edge>:/"
        seen(edge, srv.uniq("codex-beside"), srv.uniq("s"), cwd=f"{edge}:beside:/home/dev/app"),
        {"type": "intention", "agent": other.id, "text": "speak for another", "source": "declared"},
    ]}])
    expect(r.ok and r.result["refused"] == 7, f"push: {r!r}")
    expect(r.result["seen"] == [me], f"seen: {r.result}")
    evs = srv.events_since(before)
    kinds = [e["body"]["type"] for e in evs if e["actor"] == me]
    expect(kinds[:2] == ["agent_seen", "intention"], f"the step's actor and bodies: {[(e['actor'], e['body']['type']) for e in evs]}")
    mine = [e for e in evs if e["actor"] == me]
    expect(mine[0].get("idem") == f"edge:{edge}:1" and not [e for e in mine[1:] if e.get("idem")], f"the batch's idem key: {[e.get('idem') for e in mine]}")
    expect(not [e for e in evs if e["body"]["type"] == "claim_acquired"], "an edge pushed a claim")
    v = srv.version()
    r = push(srv, t, [{"seq": 1, "actor": me, "bodies": [{"type": "intention", "agent": me, "text": "again", "source": "declared"}]}])
    expect(r.ok and srv.version() == v, "a batch pushed twice was appended twice")
    before = srv.version()
    r = push(srv, t, [{"seq": 2, "actor": other.id, "bodies": [{"type": "agent_state", "agent": me, "status": "idle"}]}])
    evs = srv.events_since(before)
    expect(r.ok and evs and evs[0]["actor"] == f"{edge} (edge)", f"a batch's actor the edge does not speak for: {[e['actor'] for e in evs]}")
    held = other.claim(srv.uniq("db:edge"))["claims"][0]
    r = push(srv, t, [{"seq": 3, "actor": me, "bodies": [{"type": "claim_renewed", "id": held, "agent": me, "expires": 2**50}]}])
    expect(r.ok and r.result["refused"] == 1, f"an edge renewed another family's claim: {r!r}")
    r = push(srv, t, [{"seq": 4, "actor": "human", "bodies": [{"type": "wake_requested", "agent": me, "by": "human", "text": "go"}, {"type": "wake", "agent": me, "by": "human", "text": "go", "phase": "requested", "detail": ""}]}])
    expect(r.ok and r.result["refused"] == 2, f"an edge pushed a wake-up request: {r!r}")


@check("EDGE-8", profiles=("cloud",))
def what_an_edge_calls_its_agents_is_a_name(srv):
    t, edge = srv.token("laptop", "agent")
    me, reader = srv.uniq("codex-edge"), srv.agent()
    r = push(srv, t, [{"seq": 1, "actor": "git", "bodies": [
        {**seen(edge, me, srv.uniq("s")), "name": "the human"},
        seen(edge, 'x"><b>', srv.uniq("s")),
        {**seen(edge, srv.uniq("codex-odd"), srv.uniq("s")), "kind": "codex [act]"},
        {"type": "agent_state", "agent": me, "status": '"><b>'},
    ]}])
    expect(r.ok and r.result["refused"] == 3 and r.result["seen"] == [me], f"push: {r!r}")
    expect(srv.snapshot()["state"]["agents"][me]["name"] == "codex · app", "a name State does not make was kept")
    r = http("POST", srv.url + "/v1/rpc", {"method": "note.send", "params": {"agent": me, "to": reader.id, "text": "edge-word"}}, {"X-State": "1", "Authorization": f"Bearer {t}"})
    news = [n for n in srv.ok("notify.list", {}, reader) if "edge-word" in n["text"]]
    expect(r.ok and news and not news[0].get("from") and "Your human" not in news[0]["text"], f"an agent's words as the human's: {news}")


@check("EDGE-4", profiles=("cloud",))
def an_unreadable_event_costs_only_itself(srv):
    t, edge = srv.token("laptop", "agent")
    me = srv.uniq("codex-edge")
    before = srv.version()
    r = push(srv, t, [
        {"seq": 1, "actor": me, "bodies": [seen(edge, me, srv.uniq("s")), {"type": "from_the_future", "agent": me}]},
        {"seq": 2, "actor": me, "bodies": [{"type": "intention", "agent": me, "text": "fix the build", "source": "declared"}]},
    ])
    expect(r.ok and r.result["refused"] == 1, f"a push with one unreadable event: {r!r}")
    kinds = [e["body"]["type"] for e in srv.events_since(before) if e["actor"] == me]
    expect(kinds[:2] == ["agent_seen", "intention"], f"what the log took: {kinds}")


@check("EDGE-5", profiles=("cloud",))
def a_machine_that_joins_again_keeps_its_name(srv):
    def go_on(new, old):
        return http("POST", srv.url + "/v1/edge/continue", {"token": old}, {"Authorization": f"Bearer {new}"})

    old, edge = srv.token("laptop", "agent")
    me, s = srv.uniq("codex-edge"), srv.uniq("s")
    expect(push(srv, old, [{"seq": 1, "actor": me, "bodies": [seen(edge, me, s)]}]).ok, "the first push")
    stranger, _ = srv.token("other", "agent")
    r = go_on(stranger, old)
    expect(r.status == 400, f"a token made for another name took this one: {r!r}")
    made = srv.ok("token.create", {"name": edge, "role": "agent"}, Admin(srv))
    expect(made["name"] == f"{edge}-2", f"the name a second token of {edge} got: {made['name']}")
    new = made["token"]
    r = go_on(new, old)
    expect(r.ok and r.result["name"] == edge, f"the machine's name after it joined again: {r!r}")
    r = push(srv, new, [{"seq": 2, "actor": me, "bodies": [{"type": "intention", "agent": me, "text": "go on", "source": "declared"}]}])
    expect(r.ok and r.result["refused"] == 0, f"its agents are still its own: {r!r}")
    expect(push(srv, old, []).status == 401, "the replaced token still works")


@check("EDGE-6", profiles=("cloud",))
def a_removed_worktree_leaves_the_state(srv):
    t, edge = srv.token("laptop", "agent")
    me, path, repo = srv.uniq("codex-edge"), f"{edge}:/home/dev/app", srv.uniq("app")
    res = f"file:{repo}/src/a.ts"
    tree = {"path": path, "repo": repo, "name": "app", "branch": "x", "head": "1" * 40, "subject": "", "dirty": [], "updated": 1, "base": "main", "ahead": 1}
    ver = {"hash": "h1", "contract": "c1", "exports": ["export const a"]}
    r = push(srv, t, [{"seq": 1, "actor": me, "bodies": [
        seen(edge, me, srv.uniq("s")),
        {"type": "worktree_state", "wt": tree},
        {"type": "touched", "agent": me, "resource": res, "action": "write", "worktree": path, "file": ver, "via": "hook"},
    ]}])
    expect(r.ok and r.result["refused"] == 0, f"push: {r!r}")
    state = srv.snapshot()["state"]
    expect(path in state["worktrees"] and path in state["files"][res], "the worktree and its file are not in the state")
    r = push(srv, t, [{"seq": 2, "actor": "git", "bodies": [{"type": "worktree_state", "wt": {**tree, "ahead": 0, "gone": True}}]}])
    expect(r.ok and r.result["refused"] == 0 and path not in r.result["need_index"], f"push of a removed worktree: {r!r}")
    state = srv.snapshot()["state"]
    expect(path not in state["worktrees"], "a removed worktree is still in the state")
    expect(res not in state["files"], f"its files are still in the state: {state['files'].get(res)}")
    r = push(srv, t, [{"seq": 3, "actor": "git", "bodies": [{"type": "worktree_state", "wt": tree}]}])
    expect(r.ok and "gone" not in srv.snapshot()["state"]["worktrees"][path], f"a worktree in the same place: {r!r}")


@check("EDGE-9", profiles=("cloud",))
def a_project_with_a_new_id_is_the_same_project(srv):
    t, edge = srv.token("laptop", "agent")
    me, path, was, now = srv.uniq("codex-edge"), f"{edge}:/home/dev/young", srv.uniq("young"), srv.uniq("remote")
    old, new = f"file:{was}/db/migrations/0002_a.sql", f"file:{now}/db/migrations/0002_a.sql"
    tree = {"path": path, "repo": was, "name": "young", "branch": "x", "head": "", "subject": "", "dirty": [], "updated": 1}
    r = push(srv, t, [{"seq": 1, "actor": me, "bodies": [
        {**seen(edge, me, srv.uniq("s")), "repo": was, "worktree": path},
        {"type": "worktree_state", "wt": tree},
        {"type": "touched", "agent": me, "resource": old, "action": "write", "worktree": path, "file": {"hash": "h1"}, "via": "hook"},
    ]}])
    expect(r.ok and r.result["refused"] == 0, f"push: {r!r}")
    held, other = srv.agent(), srv.agent()
    expect(srv.ok("claim.acquire", {"resources": [old]}, held)["granted"], "the claim before")
    task = srv.ok("task.create", {"title": srv.uniq("the form"), "resources": [old]}, held)["id"]
    r = push(srv, t, [{"seq": 2, "actor": "git", "bodies": [{"type": "worktree_state", "wt": {**tree, "repo": now, "was": was}}]}])
    expect(r.ok and r.result["refused"] == 0, f"push of the new id: {r!r}")
    state = srv.snapshot()["state"]
    expect(state["agents"][me]["repo"] == now and state["worktrees"][path]["repo"] == now and not state["worktrees"][path].get("was"), "the agent and the worktree have the old id")
    expect(new in state["touches"] and old not in state["touches"] and state["tasks"][task]["resources"] == [new], "a touch or a task has the old id")
    expect(not srv.ok("claim.acquire", {"resources": [new]}, other)["granted"], "a lock taken before does not bind after")


@check("EDGE-10", profiles=("cloud",))
def a_push_made_under_another_log_is_not_taken(srv):
    t, edge = srv.token("laptop", "agent")
    me, last = srv.uniq("codex-edge"), srv.events_since(max(0, srv.version() - 1))[-1]
    batch = {"seq": 1, "actor": me, "bodies": [seen(edge, me, srv.uniq("s"))]}
    for knows in [{"seq": last["seq"] + 10**6, "ts": last["ts"]}, {"seq": last["seq"], "ts": last["ts"] - 1}]:
        r = push(srv, t, [dict(batch, knows=knows)])
        expect(r.status == 409 and r.json.get("code") == "conflict", f"a push that knows {knows}, where the log has {last['seq']} at {last['ts']}: {r!r}")
        expect(me not in srv.snapshot()["state"]["agents"], "something of it was taken")
    r = push(srv, t, [dict(batch, knows={"seq": last["seq"], "ts": last["ts"]})])
    expect(r.ok and me in srv.snapshot()["state"]["agents"], f"a push that knows this log: {r!r}")


@check("EDGE-7", profiles=("cloud",))
def a_late_step_keeps_its_time(srv):
    t, edge = srv.token("laptop", "agent")
    me, before = srv.uniq("codex-edge"), srv.version()
    last = srv.events_since(max(0, before - 1))[-1]["ts"]
    r = push(srv, t, [{"seq": 1, "actor": me, "bodies": [seen(edge, me, srv.uniq("s"))]},
                      {"seq": 2, "actor": me, "late_ms": 3_600_000, "bodies": [{"type": "intention", "agent": me, "text": "an hour ago", "source": "declared"}]}])
    expect(r.ok, f"push: {r!r}")
    ts = [e["ts"] for e in srv.events_since(before)]
    expect(ts == sorted(ts) and ts[0] >= last, f"times run backwards: {last} {ts}")
    late = next(e for e in srv.events_since(before) if e["body"]["type"] == "intention")
    expect(late["ts"] == ts[0], f"a step from an hour ago is placed at {late['ts']}, the event before it at {ts[0]}")
