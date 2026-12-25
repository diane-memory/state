#!/usr/bin/env python3
"""Writes the JSON Schemas of State protocol 0.1 from the definitions below.

The JSON files next to this script are generated: edit this file and run
`python3 spec/schemas/gen.py`. Standard library only.

Schemas follow JSON Schema draft 2020-12. Objects allow fields beyond those listed
(`additionalProperties` is not set): a reader of 0.1 must ignore fields it does not know.
"""
import json
import os

HERE = os.path.dirname(os.path.abspath(__file__))
DRAFT = "https://json-schema.org/draft/2020-12/schema"
BASE = "https://github.com/one-state/state/spec/schemas/"

S = {"type": "string"}
I = {"type": "integer"}
B = {"type": "boolean"}
N = {"type": "number"}
ANY = {}


def opt(t):
    return {"anyOf": [t, {"type": "null"}]}


def arr(t=S):
    return {"type": "array", "items": t}


def obj(required=None, optional=None, **extra):
    props = {}
    props.update(required or {})
    props.update(optional or {})
    o = {"type": "object", "properties": props}
    if required:
        o["required"] = list(required)
    o.update(extra)
    return o


def ref(name):
    return {"$ref": f"{BASE}event.schema.json#/$defs/{name}"}


# ------------------------------------------------------------------ shared object types

DEFS = {
    "Claim": obj(
        {"id": S, "agent": S, "resource": S, "mode": {"enum": ["exclusive", "shared"]}, "reason": S, "created": I, "expires": I},
        {"lease_ms": I, "waiters": {"type": "object", "additionalProperties": I}, "asker": S},
    ),
    "Task": obj(
        {"id": S, "title": S, "status": {"enum": ["open", "claimed", "blocked", "done", "cancelled"]}, "created_by": S, "created": I, "updated": I},
        {"detail": S, "assignee": opt(S), "deps": arr(), "resources": arr(), "note": opt(S), "notes": arr(obj({"by": S, "ts": I, "text": S})), "left_by": opt(S), "taken": I},
    ),
    "Decision": obj(
        {"id": S, "title": S, "status": S, "by": S, "created": I},
        {"rationale": S, "topic": opt(S), "choice": opt(S), "scope": arr(), "evidence": arr(), "supersedes": opt(S), "history": arr()},
    ),
    "Anchor": obj({"resource": S}, {"contract": opt(S), "hash": opt(S)}),
    "Memory": obj(
        {"id": S, "title": S, "body": S, "status": {"enum": ["active", "stale", "invalid", "archived"]}, "provenance": arr(), "confirmations": I,
         "importance": {"type": "integer", "minimum": 0, "maximum": 5}, "created": I, "updated": I, "fingerprint": S},
        {"keywords": arr(), "kind": S, "anchors": arr(ref("Anchor")), "derived_from": arr(), "status_reason": opt(S)},
    ),
    "Edge": obj({"from": S, "rel": S, "to": S}, {"by": S}),
    "DirtyFile": obj({"path": S, "status": S, "add": I, "del": I}),
    "Run": obj({"command": S, "commit": S, "ok": B, "by": S, "ts": I}, {"open": B, "error": S, "mends": arr()}),
    "Failure": obj({"met": arr(ref("Met"))}, {"file": S, "test": S, "error": S, "note": S}),
    "Met": obj({"by": S, "ts": I}, {"commit": S, "command": S, "over": opt(obj({"ts": I}, {"commit": S, "files": arr()}))}),
    "Trial": obj({"files": arr()}, {"since": I}),
    "Worktree": obj(
        {"path": S, "repo": S, "name": S, "branch": S, "head": S, "subject": S, "dirty": arr(ref("DirtyFile")), "updated": I},
        {"agent": opt(S), "base": S, "ahead": I, "behind": I, "origin": S, "upstream": S, "unpushed": I, "unpulled": I, "trial": opt(ref("Trial")), "store": S, "more": I, "runs": arr(ref("Run")), "fails": arr(ref("Failure")), "gone": B, "was": S},
    ),
    "Commit": obj({"sha": S, "repo": S, "worktree": S, "branch": S, "subject": S, "author": S, "ts": I, "files": arr()}, {"agent": opt(S)}),
    "Conflict": obj(
        {"id": S, "key": S, "kind": S, "severity": S, "title": S, "detail": S, "agents": arr(), "resources": arr(), "status": {"enum": ["open", "resolved"]}, "created": I},
        {"refs": arr(), "resolved_by": opt(S), "resolution": opt(S), "resolved_at": opt(I), "check": opt(S)},
    ),
    "Notification": obj(
        {"id": S, "agent": S, "kind": S, "severity": {"enum": ["high", "warn", "info"]}, "text": S, "created": I},
        {"refs": arr(), "acked": B, "key": S, "from": opt(S), "parts": arr(ref("Part"))},
    ),
    "Part": obj({"recall": S, "worktree": S, "file": S, "how": {"enum": ["has", "uses", "copy", "alike"]}}, {"name": S, "of": S, "shape": S}),
    "Recall": obj(
        {"id": S, "resource": S, "name": S, "why": S, "by": S, "created": I,
         "print": obj({"scheme": I, "tokens": I, "exact": S, "shape": S}, {"sketch": arr(I)})},
        {"line": I, "closed": opt(obj({"by": S, "at": I}, {"note": S})), "told": {"type": "object", "additionalProperties": arr(ref("Part"))}, "heard": arr()},
    ),
    "FileVer": obj({"hash": S}, {"contract": opt(S), "exports": arr()}),
    "PlanItem": obj({"text": S, "status": S}, {"id": S}),
}

# ------------------------------------------------------------------ the 35 event bodies

# who may ask for a wake-up: the human, a person ("human <name>") or a supervisor
OPERATOR = {"type": "string", "pattern": "^(human$|human |supervisor)"}

BODIES = {
    "agent_seen": ({"agent": S, "kind": S, "name": S, "session": S, "cwd": S}, {"repo": opt(S), "worktree": opt(S), "branch": opt(S)}),
    "agent_state": ({"agent": S, "status": S}, {}),
    "intention": ({"agent": S, "text": S, "source": S}, {"resources": arr(), "plan": arr(ref("PlanItem"))}),
    "asked": ({"agent": S, "text": S}, {}),
    "touched": ({"agent": S, "resource": S, "action": S}, {"worktree": opt(S), "file": opt(ref("FileVer")), "via": S, "recalled": arr(ref("Part"))}),
    "contract_changed": ({"resource": S, "removed": arr(), "added": arr()}, {"agent": opt(S), "worktree": opt(S), "contract": opt(S), "exports": arr()}),
    "claim_acquired": ({"claim": ref("Claim")}, {}),
    "claim_released": ({"id": S, "by": S, "reason": S}, {"resource": S}),
    "claim_renewed": ({"id": S, "agent": S, "expires": I}, {}),
    "claim_blocked": ({"agent": S, "claim": S, "resource": S}, {}),
    "task_created": ({"task": ref("Task")}, {}),
    "task_changed": ({"id": S, "by": S}, {"status": opt(S), "assignee": opt(S), "note": opt(S), "edit": obj({}, {"title": S, "detail": S, "deps": arr(), "resources": arr()})}),
    "decision_recorded": ({"decision": ref("Decision")}, {}),
    "decision_status": ({"id": S, "status": S}, {"by": opt(S)}),
    "memory_stored": ({"memory": ref("Memory")}, {}),
    "memory_confirmed": ({"id": S, "agent": S}, {"anchors": arr(ref("Anchor"))}),
    "memory_status": ({"id": S, "status": S, "reason": S}, {"anchors": opt(arr(ref("Anchor")))}),
    "edge_set": ({"edge": ref("Edge"), "removed": B}, {}),
    "worktree_state": ({"wt": ref("Worktree")}, {}),
    "commit": ({"commit": ref("Commit")}, {}),
    "conflict_opened": ({"conflict": ref("Conflict")}, {}),
    "conflict_resolved": ({"id": S, "by": S, "note": S}, {}),
    "agent_owner": ({"agent": S, "owner": S, "owner_name": S}, {}),
    "conflict_checked": ({"id": S, "agent": S, "verdict": S, "evidence": S}, {}),
    "conflict_joined": ({"id": S, "agent": S}, {}),
    "wake": ({"agent": S, "by": S, "text": S, "phase": S}, {"detail": S}),
    "wake_requested": ({"agent": S, "by": OPERATOR, "text": S}, {}),
    "snoozed": ({"id": S, "until": I, "by": S}, {}),
    "forgotten": ({"before": I}, {}),
    "agent_control": ({"agent": S, "paused": B, "by": S, "reason": S}, {}),
    "recalled": ({"recall": ref("Recall")}, {}),
    "recall_closed": ({"id": S, "by": S}, {"note": S}),
    "notified": ({"n": ref("Notification")}, {}),
    "acked": ({"agent": S, "ids": arr()}, {}),
    "note": ({"from": S, "text": S}, {"to": opt(S), "report": B}),
}


def body_schema(kind, req, opt_):
    r = {"type": {"const": kind}}
    r.update(req)
    return obj(r, opt_)


def event_schema():
    defs = dict(DEFS)
    for k, (req, o) in BODIES.items():
        defs["body_" + k] = body_schema(k, req, o)
    defs["Body"] = {"oneOf": [{"$ref": f"#/$defs/body_{k}"} for k in BODIES]}
    return {
        "$schema": DRAFT,
        "$id": BASE + "event.schema.json",
        "title": "State protocol 0.1 event (event schema version 1)",
        "type": "object",
        "required": ["seq", "ts", "v", "actor", "body"],
        "properties": {
            "seq": {"type": "integer", "minimum": 1},
            "ts": I,
            "v": {"const": 1},
            "actor": S,
            "idem": S,
            "cause": {"type": "integer", "minimum": 1},
            "body": {"$ref": "#/$defs/Body"},
        },
        "$defs": defs,
    }


# ------------------------------------------------------------------ methods

LIST = {"anyOf": [arr(), S]}  # [RPC-3]: an array, or a comma-separated string
CALLER = {"agent": S, "kind": S, "cwd": S}
OKR = obj({"ok": {"const": True}})
EV = {"$ref": BASE + "event.schema.json"}
AGENT = obj(
    {"id": S, "kind": S, "name": S, "session": S, "cwd": S, "status": S, "first_seen": I, "last_seen": I, "writes": I},
    {"repo": opt(S), "worktree": opt(S), "branch": opt(S), "intention": opt(ANY), "paused": opt(ANY), "owner": opt(S), "owner_name": opt(S)},
)
DENIED = obj({"resource": S, "held_by": S, "claim": S, "mode": S, "reason": S, "expires_in_min": I, "renewed_while_active": B})
CLAIM_RESULT = {"oneOf": [
    obj({"granted": {"const": True}, "claims": arr(), "expires_in_s": I, "lease": B, "resources": arr(), "notes": arr()}, {"no_such": arr(), "waited_for": B, "advisory": arr(), "note": S, "about": arr()}),
    obj({"granted": {"const": False}, "denied": arr(DENIED), "next": S}),
]}
TEXT = obj({"text": S})
TASK_NOTES = arr(obj({"by": S, "text": S}, {"ago_min": I}))
# what a claim and task.get answer: (required, optional)
TASK_FULL = ({"id": S, "title": S, "detail": S},
             {"resources": arr(), "notes": TASK_NOTES, "after": arr(obj({"id": S, "title": S, "status": S}, {"notes": TASK_NOTES})), "work": arr()})
DEP = obj({"resource": S, "via": S}, {"by": S})
NOTE = {"id": S, "title": S, "status": S, "score": N, "by": arr(), "by_names": arr(), "anchors": arr()}
CHOICE = {"id": S, "title": S, "status": S, "by": S, "by_name": S}


RECALL_PART = obj({"file": S, "name": S, "how": S, "worktree": S}, {"says": S, "agent": opt(S)})
RECALL_FOUND = obj(
    {"text": S, "id": opt(S), "resource": S, "name": S, "concerned": arr(obj({"agent": S, "label": S, "parts": arr(RECALL_PART)})), "readers": arr(), "others": I},
    {"line": I, "tokens": I, "told": opt(arr()), "duplicate": B, "main": arr(RECALL_PART), "left": arr(RECALL_PART),
     "alike": arr(obj({"file": S, "name": S, "worktree": S, "likeness": N}, {"agent": opt(S)})), "same_on": arr(), "other_on": arr(), "unknown": arr()},
)


def m(params_req=None, params_opt=None, result=ANY, caller=False):
    po = dict(CALLER) if caller else {}
    po.update(params_opt or {})
    return {"params": obj(params_req or {}, po), "result": result}


METHODS = {
    # identity
    "whoami": m(result={"anyOf": [
        obj({"local": {"const": True}, "operator": B}, {"machine": opt(S), "owner": opt(S)}),
        obj({"name": S, "role": S}, {"owner": opt(S)}),
    ]}),
    "workspaces": m(result=arr(obj({"key": S, "name": S, "version": I, "default": B}, {"url": opt(S)}))),
    "agent.whoami": m(result=obj({"agent": S}), caller=True),
    "agents.list": m(result=arr(AGENT)),
    "intent.set": m({"text": S}, {"resources": LIST}, obj({"ok": {"const": True}, "notes": arr()}, {"about": arr()}), caller=True),
    "mcp.closed": m(result=obj({"ended": B}), caller=True),
    # claims
    "claim.acquire": m({"resources": LIST}, {"mode": {"enum": ["exclusive", "shared"]}, "ttl_s": I, "reason": S, "force": B, "retry": ANY}, CLAIM_RESULT, caller=True),
    "claim.release": m(None, {"ids": LIST, "resources": LIST, "others": B, "reason": S, "by": S}, obj({"released": I}, {"held_by": arr()}), caller=True),
    "lock.freeze": m({"resources": LIST}, {"reason": S, "ttl_s": I, "as": S, "by": S}, CLAIM_RESULT, caller=True),
    # tasks
    "task.create": m({"title": S}, {"detail": S, "assignee": S, "deps": LIST, "resources": LIST, "note": S, "idem": S}, obj({"id": opt(S), "duplicate": B}), caller=True),
    "task.claim": m({"id": S}, {"note": S}, {"oneOf": [
        obj({"claimed": {"const": True}, **TASK_FULL[0]}, {**TASK_FULL[1], "about": arr()}),
        obj({"claimed": {"const": False}, "reason": S}, {"open": arr(obj({"id": S, "title": S}, {"meant_for": S}))}),
    ]}, caller=True),
    "task.update": m({"id": S}, {"status": {"enum": ["open", "claimed", "done", "cancelled", "blocked"]}, "assignee": S, "note": S, "title": S, "detail": S, "deps": LIST, "resources": LIST},
                     obj({"ok": {"const": True}}, {"locks_released": I, "can_start": arr(obj({"id": S, "title": S}, {"meant_for": S}))}), caller=True),
    "task.get": m({"id": S}, None, obj({**TASK_FULL[0], "status": S, "created_by": S}, {**TASK_FULL[1], "holder": opt(S)}), caller=True),
    "task.list": m(None, {"status": S}, arr(ref("Task"))),
    "task.text": m(None, {"id": S}, obj({"text": S}, {"none": B}), caller=True),
    "task.ready": m(None, {"landed": B, "resources": LIST, "seen": LIST},
                    obj({"claimable": B, "others_work": B, "news": B}, {"any_news": B, "landed": LIST, "seen": LIST, "alone": B}), caller=True),
    # decisions
    "decision.record": m({"title": S}, {"rationale": S, "topic": S, "choice": S, "scope": LIST, "evidence": LIST, "supersedes": S, "separate": B},
                         {"anyOf": [obj({"id": opt(S), "conflicts": arr()}), obj({"id": opt(S), "duplicate": {"const": True}}, {"superseded": S, "said": S, "first": obj({"title": S, "choice": opt(S), "by": S})})]}, caller=True),
    "decision.status": m({"id": S, "status": {"enum": ["active", "superseded", "revoked", "rejected"]}}, {"by": S}, OKR, caller=True),
    "decision.list": m(None, {"all": B}, arr(ref("Decision"))),
    # memory
    "memory.remember": m({"title": S}, {"body": S, "keywords": LIST, "note_kind": S, "kind": S, "anchors": LIST, "derived_from": LIST, "importance": I, "separate": B},
                         {"anyOf": [obj({"id": opt(S), "merged": {"const": False}}), obj({"id": S, "merged": {"const": True}}, {"first": obj({"title": S, "body": S, "by": opt(S)})})]}, caller=True),
    "memory.recall": m(None, {"query": S, "limit": I, "all": B, "brief": B}, obj({
        "memories": arr({"anyOf": [obj(dict(NOTE, body=S), {"why_stale": opt(S)}), obj(dict(NOTE, seen={"const": True}), {"why_stale": opt(S)})]}),
        "decisions": arr({"anyOf": [obj(dict(CHOICE, rationale=S), {"topic": opt(S), "choice": opt(S), "scope": arr()}), obj(dict(CHOICE, seen={"const": True}))]}),
    }, {"more": obj({"memories": I, "decisions": I})})),
    "memory.status": m({"id": S, "status": {"enum": ["active", "stale", "invalid", "archived"]}}, {"reason": S}, OKR, caller=True),
    # dependencies
    "edge.add": m({"from": S, "to": S}, {"rel": S}, OKR, caller=True),
    "edge.remove": m({"from": S, "to": S}, {"rel": S}, OKR, caller=True),
    "deps.of": m({"resource": S}, None, obj({"resource": S, "depends_on": arr(DEP), "dependents": arr(DEP)}), caller=True),
    # notifications and notes
    "notify.list": m(result=arr(ref("Notification")), caller=True),
    "notify.ack": m(None, {"ids": LIST}, obj({"acked": I}), caller=True),
    "note.send": m({"text": S}, {"to": S, "all_matching": B, "report": B, "from": S, "by": S}, obj({"ok": {"const": True}, "text": S}), caller=True),
    # conflicts
    "conflict.open": m({"title": S}, {"detail": S, "conflict_kind": S, "kind": S, "severity": S, "agents": LIST, "resources": LIST, "refs": LIST},
                       obj({"id": opt(S)}, {"duplicate": B}), caller=True),
    "conflict.resolve": m({"id": S}, {"note": S}, obj({"ok": {"const": True}}, {"already": B}), caller=True),
    # recalls
    "recall.show": m({"resource": S}, {"worktree": opt(S)}, RECALL_FOUND, caller=True),
    "recall.open": m({"resource": S, "text": S}, {"worktree": opt(S)}, RECALL_FOUND, caller=True),
    "recall.list": m(result=obj({"text": S, "recalls": arr(obj({"id": S}, {"resource": S, "name": S, "why": S, "by": S, "created": I, "told": I, "clean": I, "left": arr(), "unread": arr(), "ended": I, "main": I, "over": B}))}), caller=True),
    "recall.close": m({"id": S}, {"note": S}, obj({"ok": {"const": True}, "text": S}, {"already": B}), caller=True),
    # interventions
    "agent.control": m({"id": S}, {"paused": B, "reason": S, "by": S}, obj({"ok": {"const": True}, "text": S}), caller=True),
    "agent.wake": m({"id": S}, {"text": S, "by": S}, ANY, caller=True),
    "attention.snooze": m({"id": S}, {"hours": N, "by": S}, OKR, caller=True),
    # cloud administration
    "token.create": m(None, {"name": S, "role": {"enum": ["agent", "operator", "admin"]}, "ttl_days": I},
                      obj({"token": S, "name": S, "role": S, "workspace": S, "join": S})),
    "token.list": m(result=obj({"tokens": arr(obj({"id": S, "name": S, "role": S, "created": I, "last_used": I, "expires": I, "revoked": I}, {"owner": opt(S)}))})),
    "token.revoke": m(None, {"id": S, "name": S}, obj({"revoked": I})),
    # the log and waiting
    "log.after": m(None, {"since": I, "limit": I}, obj({"events": arr(EV), "version": I, "boot": I, "now": I})),
    "log.snapshot": m(result=obj({"state": obj({"version": I, "at": I, "agents": {"type": "object"}, "claims": {"type": "object"}, "tasks": {"type": "object"},
                                                 "decisions": {"type": "object"}, "memories": {"type": "object"}, "edges": arr(ref("Edge")),
                                                 "conflicts": {"type": "object"}, "notifications": {"type": "object"}}),
                                  "version": I, "boot": I, "now": I})),
    "state.wait": m(None, {"since": I, "timeout_s": I, "events": B, "ts": opt(I)}, {"anyOf": [
        obj({"version": I, "changes": arr(), "total": I, "attention": I}),
        obj({"events": arr(EV), "version": I, "boot": I, "now": I}, {"other_log": {"const": True}}),
    ]}, caller=True),
    "state.changes": m(None, {"since": I}, obj({"version": I, "since": I, "changes": arr(), "total": I}), caller=True),
    "state.sync": m(None, {"since": I, "resources": arr()}, obj({"version": I, "agent": S, "text": S}), caller=True),
    "events": m(None, {"before": I, "limit": I, "since_ms": I},
                arr(obj({"seq": I, "ts": I, "actor": S, "kind": S, "text": S}, {"agent": opt(S), "repo": opt(S), "cause": opt(I)}))),
    "hook": m({"kind": S}, {"payload": ANY}, obj({"reply": S})),
    # views (informative results: only the top-level type is fixed)
    "state.snapshot": m(result=obj({"version": I})),
    "state.overview": m(params_opt={"about": S}, result=obj({"text": S, "version": I}), caller=True),
    "state.report": m(None, {"format": S}, {"type": "object"}),
    "state.graph": m(result={"type": "object"}),
    "state.value": m(None, {"days": N}, {"type": "object"}),
    "digest": m(None, {"agent": S, "period": S, "format": S}, {"type": "object"}),
    "attention": m(None, {"all": B, "format": S}, {"anyOf": [obj({"items": arr({"type": "object"})}), obj({"text": S, "count": I})]}),
    "events.search": m(None, {"query": S, "type": S, "agent": S, "period": S}, TEXT),
    "view.agent": m({"id": S}, None, {"type": "object"}),
    "view.file": m({"resource": S}, None, {"type": "object"}, caller=True),
    "branch.report": m(None, {"branch": S, "agent": S}, TEXT),
    "branch.log": m({"worktree": S}, None, {"type": "object"}),
    "branch.diff": m(None, {"worktree": S, "agent": S}, {"type": "object"}),
    "repo.scan": m({"cwd": S}, None, obj({"project": S, "worktrees": arr({"type": "object"}), "files": I, "links": I, "examples": arr(ANY)})),
    "feed.take": m(None, {"seat": S, "cwd": S, "mode": S, "every_min": N, "open": B}, {"type": "object"}),
    "metrics": m(result={"type": "object"}),
    "traces": m(None, {"agent": S}, arr({"type": "object"})),
    "debug.hooks": m(result=arr({"type": "object"})),
}


def method_schema(name, d):
    return {
        "$schema": DRAFT,
        "$id": f"{BASE}methods/{name}.json",
        "title": f"State protocol 0.1: {name}",
        "description": "See spec/methods.md. $defs.params validates the call's params, $defs.result the result inside {ok: true, result}.",
        "$defs": {"params": d["params"], "result": d["result"]},
    }


def write(path, value):
    with open(path, "w") as f:
        json.dump(value, f, indent=1, sort_keys=False)
        f.write("\n")


def main():
    write(os.path.join(HERE, "event.schema.json"), event_schema())
    os.makedirs(os.path.join(HERE, "methods"), exist_ok=True)
    for name, d in METHODS.items():
        write(os.path.join(HERE, "methods", f"{name}.json"), method_schema(name, d))
    write(os.path.join(HERE, "envelope.schema.json"), {
        "$schema": DRAFT,
        "$id": BASE + "envelope.schema.json",
        "title": "State protocol 0.1: RPC request and response",
        "$defs": {
            "request": obj({"method": S}, {"params": {"type": "object"}}),
            "response": {"oneOf": [obj({"ok": {"const": True}, "result": ANY}), obj({"ok": {"const": False}, "error": S, "code": {"type": "string", "description": "HTTP-10: unauthenticated, forbidden, unknown_method, bad_param, not_found, conflict, unavailable, internal; unknown codes mean bad_param"}})]},
        },
    })
    print(f"wrote event.schema.json, envelope.schema.json and {len(METHODS)} method schemas")


if __name__ == "__main__":
    main()
